package org.proxyma.backend.organisation

import tools.jackson.databind.JsonNode
import tools.jackson.databind.ObjectMapper
import java.math.BigDecimal

/**
 * Deterministic JSON encoding used for config equality and content hashes.
 * Object member order, whitespace and number spelling (`1` vs `1.0`, `-0` vs
 * `0`, exponent notation) do not create a distinct representation.
 */
internal object CanonicalJson {

	fun encode(objectMapper: ObjectMapper, node: JsonNode): String = buildString {
		appendNode(this, node, objectMapper)
	}

	private fun appendNode(out: StringBuilder, node: JsonNode, mapper: ObjectMapper) {
		when {
			node.isNull -> out.append("null")
			node.isBoolean -> out.append(node.asBoolean())
			node.isNumber -> {
				val number = node.decimalValue().stripTrailingZeros()
				if (number.compareTo(BigDecimal.ZERO) == 0) {
					out.append("0")
				} else {
					out.append(number.toPlainString())
				}
			}
			node.isString -> out.append(mapper.writeValueAsString(node.asString()))
			node.isArray -> {
				out.append('[')
				for (index in 0 until node.size()) {
					if (index > 0) out.append(',')
					appendNode(out, node.get(index), mapper)
				}
				out.append(']')
			}
			node.isObject -> {
				out.append('{')
				val names = node.propertyNames().sorted()
				for ((index, name) in names.withIndex()) {
					if (index > 0) out.append(',')
					out.append(mapper.writeValueAsString(name))
					out.append(':')
					appendNode(out, node.get(name), mapper)
				}
				out.append('}')
			}
			else -> out.append(node.toString())
		}
	}
}
