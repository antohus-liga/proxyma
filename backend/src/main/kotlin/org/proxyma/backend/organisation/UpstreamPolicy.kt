package org.proxyma.backend.organisation

import java.net.Inet4Address
import java.net.InetAddress
import java.net.URI

/**
 * Backend copy of the proxy's upstream target policy.
 *
 * The proxy remains the final authority at connection time, but the backend
 * rejects the same URLs during validation so the editor fails fast. Keep the
 * rules aligned with `proxy/src/upstream_policy.rs`.
 */
class UpstreamPolicy(
	allowPrivateUpstreams: Boolean,
	rewriteLocalhost: Boolean,
	hostGateway: String,
	upstreamDeny: List<String>,
) {

	enum class Error {
		InvalidUrl,
		CredentialsNotAllowed,
		Denied,
		OwnListener,
	}

	private data class Rule(val host: Host, val port: Int)
	private data class CidrRule(val network: IpNetwork)

	private sealed interface Host {
		data class Ip(val address: InetAddress) : Host
		data class Domain(val value: String) : Host
	}

	private val allowPrivateUpstreams = allowPrivateUpstreams
	private val rewriteLocalhost = rewriteLocalhost
	private val gatewayHost = normalizeGateway(hostGateway)
		?.let { hostFromLiteralOrDomain(it) }
		?: throw IllegalArgumentException("host gateway is not a valid host name or IP address")
	private val hostPortRules = mutableListOf<Rule>()
	private val cidrRules = mutableListOf<CidrRule>()

	init {
		for (entry in upstreamDeny) {
			when (val parsed = parseDenyEntry(entry)) {
				is Rule -> hostPortRules += parsed
				is CidrRule -> cidrRules += parsed
				null -> throw IllegalArgumentException("invalid upstream deny entry: $entry")
			}
		}
	}

	fun validateUrl(raw: String): Error? {
		val parsed = parseUrl(raw) ?: return Error.InvalidUrl
		if (!parsed.scheme.equals("http", ignoreCase = true) &&
			!parsed.scheme.equals("https", ignoreCase = true)
		) {
			return Error.InvalidUrl
		}
		if (parsed.host == null) {
			return Error.InvalidUrl
		}
		if (parsed.hasCredentials) {
			return Error.CredentialsNotAllowed
		}
		val port = parsed.port ?: if (parsed.scheme.equals("https", ignoreCase = true)) 443 else 80

		// Check the URL as written first, so a deny entry for a loopback name
		// cannot be bypassed by rewriting.
		checkHost(parsed.host, port, checkListener = false)?.let { return it }

		val rewritten = if (rewriteLocalhost && isRewritableLoopback(parsed.host)) gatewayHost else parsed.host
		checkHost(rewritten, port, checkListener = true)?.let { return it }
		return null
	}

	private data class ParsedUrl(
		val scheme: String,
		val host: Host?,
		val port: Int?,
		val hasCredentials: Boolean,
	)

	private fun parseUrl(raw: String): ParsedUrl? {
		val uri = runCatching { URI(raw) }.getOrNull() ?: return null
		val scheme = uri.scheme ?: return null
		val rawAuthority = uri.rawAuthority ?: return ParsedUrl(scheme, null, null, false)
		val at = rawAuthority.indexOf('@')
		val hasCredentials = at > 0
		val hostText = uri.host
		val host: Host? = if (hostText.isNullOrEmpty()) {
			// Some invalid authorities make URI.getHost return null. Only accept
			// a host we can actually parse as a literal IP or DNS domain.
			null
		} else if (hostText.startsWith('[') && hostText.endsWith(']')) {
			val address = IpAddresses.parseLiteral(hostText.substring(1, hostText.length - 1))
				?: return null
			Host.Ip(IpAddresses.canonical(address))
		} else {
			val literal = IpAddresses.parseLiteral(hostText)
			if (literal != null) {
				Host.Ip(IpAddresses.canonical(literal))
			} else {
				val normalized = normalizeDomain(hostText)
				if (normalized.isEmpty()) return null
				Host.Domain(normalized)
			}
		}
		val explicitPort = uri.port
		val port: Int? = when {
			explicitPort == -1 -> null
			explicitPort !in 1..65535 -> return null
			else -> explicitPort
		}
		return ParsedUrl(scheme, host, port, hasCredentials)
	}

	private fun isRewritableLoopback(host: Host): Boolean = when (host) {
		is Host.Domain -> host.value == "localhost"
		is Host.Ip -> {
			val bytes = host.address.address
			val v4 = bytes.size == 4 && bytes[0] == 127.toByte() &&
				bytes[1] == 0.toByte() && bytes[2] == 0.toByte() && bytes[3] == 1.toByte()
			val v6 = bytes.size == 16 && bytes.drop(15).single() == 1.toByte() && bytes.take(15).all { it == 0.toByte() }
			v4 || v6
		}
	}

	private fun checkHost(host: Host, port: Int, checkListener: Boolean): Error? {
		return when (host) {
			is Host.Domain -> {
				if (hostPortRules.any { it.port == port && it.host == host }) {
					return Error.Denied
				}
				if (checkListener && host.value == "localhost" && port == LISTEN_PORT) {
					return Error.OwnListener
				}
				null
			}
			is Host.Ip -> checkIp(host.address, port, checkListener)
		}
	}

	private fun checkIp(address: InetAddress, port: Int, checkListener: Boolean): Error? {
		val canonical = IpAddresses.canonical(address)
		if (isAlwaysDenied(canonical)) {
			return Error.Denied
		}
		if (!allowPrivateUpstreams && isPrivateOrLoopback(canonical)) {
			return Error.Denied
		}
		for (rule in cidrRules) {
			if (rule.network.contains(canonical)) {
				return Error.Denied
			}
		}
		for (rule in hostPortRules) {
			val host = rule.host
			if (rule.port == port && host is Host.Ip && host.address == canonical) {
				return Error.Denied
			}
		}
		if (checkListener && port == LISTEN_PORT && isListenerAddress(canonical)) {
			return Error.OwnListener
		}
		return null
	}

	private fun isListenerAddress(canonical: InetAddress): Boolean {
		// The proxy container always listens on 0.0.0.0:8080.
		val bytes = canonical.address
		if (bytes.size == 4) {
			return canonical.isLoopbackAddress ||
				bytes.all { it == 0.toByte() }
		}
		return false
	}

	private fun parseDenyEntry(entry: String): Any? {
		val trimmed = entry.trim()
		if (trimmed.isEmpty()) {
			return null
		}
		if (trimmed.contains('/')) {
			val network = IpAddresses.parseNetwork(trimmed) ?: return null
			return CidrRule(network)
		}
		val colon = trimmed.lastIndexOf(':')
		if (colon <= 0) {
			return null
		}
		val hostPart = trimmed.substring(0, colon)
		val port = trimmed.substring(colon + 1).toIntOrNull()?.takeIf { it in 1..65535 } ?: return null
		val host = parseHostMatcher(hostPart) ?: return null
		return Rule(host, port)
	}

	private fun parseHostMatcher(raw: String): Host? {
		val host = raw.trim()
		if (host.isEmpty() || host.any { it.isWhitespace() || it == '/' || it == '@' || it == '?' || it == '#' }) {
			return null
		}
		if (host.startsWith('[') || host.endsWith(']')) {
			if (!(host.startsWith('[') && host.endsWith(']'))) {
				return null
			}
			val inner = host.substring(1, host.length - 1)
			val address = IpAddresses.parseLiteral(inner) ?: return null
			return Host.Ip(IpAddresses.canonical(address))
		}
		val literal = IpAddresses.parseLiteral(host)
		if (literal != null) {
			return Host.Ip(IpAddresses.canonical(literal))
		}
		val domain = normalizeDomain(host)
		return if (domain.isEmpty()) null else Host.Domain(domain)
	}

	private fun normalizeGateway(raw: String): String? {
		val trimmed = raw.trim()
		val inner = if (trimmed.startsWith('[') && trimmed.endsWith(']')) {
			trimmed.substring(1, trimmed.length - 1)
		} else {
			trimmed
		}
		if (inner.isEmpty() || inner.any { it.isWhitespace() || it == '/' || it == '?' || it == '#' || it == '@' }) {
			return null
		}
		val literal = IpAddresses.parseLiteral(inner)
		if (literal != null) {
			return IpAddresses.canonical(literal).hostAddress
		}
		if (trimmed.startsWith('[') || trimmed.endsWith(']')) {
			return null
		}
		if (inner.equals("localhost", ignoreCase = true)) {
			return "localhost"
		}
		if (!inner.all { it.isLetterOrDigit() || it == '-' || it == '.' || it == '_' }) {
			return null
		}
		return inner.lowercase()
	}

	private fun hostFromLiteralOrDomain(raw: String): Host? {
		val literal = IpAddresses.parseLiteral(raw)
		if (literal != null) {
			return Host.Ip(IpAddresses.canonical(literal))
		}
		return Host.Domain(normalizeDomain(raw))
	}

	private fun normalizeDomain(value: String): String =
		value.trim().trimEnd('.').lowercase()

	private fun isAlwaysDenied(address: InetAddress): Boolean {
		val bytes = address.address
		if (address is Inet4Address) {
			val first = bytes[0].toInt() and 0xff
			val second = bytes[1].toInt() and 0xff
			val linkLocal = first == 169 && second == 254
			val unspecified = bytes.all { it == 0.toByte() }
			val multicast = first in 224..239
			return linkLocal || unspecified || multicast
		}
		var allZero = true
		for (byte in bytes) {
			if (byte != 0.toByte()) {
				allZero = false
				break
			}
		}
		val first = bytes[0].toInt() and 0xff
		val second = bytes[1].toInt() and 0xff
		val linkLocal = first == 0xfe && (second and 0xc0) == 0x80
		val multicast = first == 0xff
		return linkLocal || allZero || multicast
	}

	private fun isPrivateOrLoopback(address: InetAddress): Boolean {
		val bytes = address.address
		if (address is Inet4Address) {
			val first = bytes[0].toInt() and 0xff
			val second = bytes[1].toInt() and 0xff
			val loopback = first == 127
			val private = first == 10 ||
				(first == 172 && second in 16..31) ||
				(first == 192 && second == 168)
			return loopback || private
		}
		val first = bytes[0].toInt() and 0xff
		val second = bytes[1].toInt() and 0xff
		var loopback = true
		for (index in 0 until 15) {
			if (bytes[index] != 0.toByte()) loopback = false
		}
		if (bytes[15] != 1.toByte()) loopback = false
		val uniqueLocal = (first and 0xfe) == 0xfc
		val siteLocal = first == 0xfe && (second and 0xc0) == 0xc0
		return loopback || uniqueLocal || siteLocal
	}

	companion object {
		const val LISTEN_PORT = 8080
	}
}
