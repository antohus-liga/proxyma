package org.proxyma.backend.organisation

import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress

/**
 * Literal IP and CIDR parsing that mirrors the proxy's `IpAddr` / `IpNet`
 * parsing. Host names are never resolved here: config validation and log
 * ingestion must not perform DNS lookups on untrusted input.
 */
object IpAddresses {

	fun parseLiteral(raw: String): InetAddress? {
		if (raw.isEmpty() || raw.any { it.isWhitespace() }) {
			return null
		}
		if (raw.contains(':')) {
			if (raw.contains('%')) {
				return null
			}
			// A colon can never be part of a host name, so this is a literal
			// parse and cannot trigger a DNS lookup.
			if (raw.any { !(it.isDigit() || it in 'a'..'f' || it in 'A'..'F' || it == ':' || it == '.') }) {
				return null
			}
			val parsed = runCatching { InetAddress.getByName(raw) }.getOrNull() ?: return null
			return when (parsed) {
				is Inet6Address -> parsed
				is Inet4Address -> {
					// The JDK collapses IPv4-mapped IPv6 literals to Inet4Address.
					// Rebuild the 16-byte form so prefix lengths and canonicalisation
					// still see an IPv6 literal here.
					val v4 = parsed.address
					val mapped = ByteArray(16)
					mapped[10] = 0xff.toByte()
					mapped[11] = 0xff.toByte()
					System.arraycopy(v4, 0, mapped, 12, 4)
					Inet6Address.getByAddress(null, mapped, null)
				}
				else -> null
			}
		}
		val parts = raw.split('.')
		if (parts.size != 4) {
			return null
		}
		val bytes = ByteArray(4)
		for ((index, part) in parts.withIndex()) {
			if (part.isEmpty() || part.length > 3 || part.any { !it.isDigit() }) {
				return null
			}
			if (part.length > 1 && part.startsWith('0')) {
				return null
			}
			val value = part.toIntOrNull() ?: return null
			if (value !in 0..255) {
				return null
			}
			bytes[index] = value.toByte()
		}
		return InetAddress.getByAddress(bytes)
	}

	/** IPv4-mapped IPv6 addresses are compared as IPv4, like the proxy. */
	fun canonical(address: InetAddress): InetAddress {
		val bytes = address.address
		if (bytes.size == 16) {
			var mapped = true
			for (index in 0 until 10) {
				if (bytes[index] != 0.toByte()) {
					mapped = false
					break
				}
			}
			if (mapped && bytes[10] == 0xff.toByte() && bytes[11] == 0xff.toByte()) {
				return InetAddress.getByAddress(bytes.copyOfRange(12, 16))
			}
		}
		return address
	}

	fun parseNetwork(raw: String): IpNetwork? {
		if (raw.isEmpty() || raw.any { it.isWhitespace() }) {
			return null
		}
		val slash = raw.indexOf('/')
		if (slash < 0) {
			val address = parseLiteral(raw) ?: return null
			return IpNetwork(address, if (address is Inet4Address) 32 else 128)
		}
		if (slash != raw.lastIndexOf('/')) {
			return null
		}
		val address = parseLiteral(raw.substring(0, slash)) ?: return null
		val prefixText = raw.substring(slash + 1)
		if (prefixText.isEmpty() || prefixText.length > 3 || prefixText.any { !it.isDigit() }) {
			return null
		}
		if (prefixText.length > 1 && prefixText.startsWith('0')) {
			return null
		}
		val prefix = prefixText.toIntOrNull() ?: return null
		val max = if (address is Inet4Address) 32 else 128
		if (prefix !in 0..max) {
			return null
		}
		return IpNetwork(address, prefix)
	}
}

data class IpNetwork(
	val address: InetAddress,
	val prefixLength: Int,
) {
	fun contains(other: InetAddress): Boolean {
		val networkBytes = address.address
		val targetBytes = other.address
		if (networkBytes.size != targetBytes.size) {
			return false
		}
		var remaining = prefixLength
		for (index in networkBytes.indices) {
			if (remaining <= 0) {
				return true
			}
			val bits = minOf(8, remaining)
			val mask = (0xff shl (8 - bits)) and 0xff
			if ((networkBytes[index].toInt() and mask) != (targetBytes[index].toInt() and mask)) {
				return false
			}
			remaining -= bits
		}
		return true
	}
}
