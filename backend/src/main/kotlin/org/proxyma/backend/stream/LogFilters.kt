package org.proxyma.backend.stream

import org.proxyma.backend.common.api.ApiException
import org.proxyma.backend.organisation.IpAddresses
import org.springframework.http.HttpStatus
import java.net.InetAddress

data class LogFilters(
	val actions: Set<LogAction> = emptySet(),
	val ip: InetAddress? = null,
	val statusCode: Int? = null,
	val statusClass: Int? = null,
) {
	init {
		require(statusCode == null || statusClass == null) {
			"statusCode and statusClass are mutually exclusive"
		}
	}

	fun matches(log: LogEvent): Boolean {
		if (actions.isNotEmpty() && log.action !in actions) {
			return false
		}
		if (ip != null) {
			val address = IpAddresses.parseLiteral(log.clientIp)
				?.let(IpAddresses::canonical)
				?: return false
			if (address != ip) {
				return false
			}
		}
		if (statusCode != null && log.status != statusCode) {
			return false
		}
		if (statusClass != null && log.status / 100 != statusClass) {
			return false
		}
		return true
	}

	companion object {
		val NONE = LogFilters()

		fun parse(
			actions: List<String>?,
			ip: String?,
			status: String?,
		): LogFilters {
			val parsedActions = actions.orEmpty().map { raw ->
				LogAction.fromWire(raw) ?: throw invalid("Unknown action filter '$raw'.")
			}.toSet()

			val parsedIp = ip?.let { raw ->
				IpAddresses.parseLiteral(raw)?.let(IpAddresses::canonical)
					?: throw invalid("The ip filter must be an IP address.")
			}

			val parsedStatus = status?.let { raw ->
				when {
					STATUS_CLASS.matches(raw) -> null to (raw[0] - '0')
					STATUS_CODE.matches(raw) -> raw.toInt() to null
					else -> throw invalid("The status filter must be an HTTP status code or class such as 5xx.")
				}
			}

			return LogFilters(
				actions = parsedActions,
				ip = parsedIp,
				statusCode = parsedStatus?.first,
				statusClass = parsedStatus?.second,
			)
		}

		private fun invalid(detail: String) = ApiException(
			status = HttpStatus.BAD_REQUEST,
			code = "INVALID_PARAMETER",
			message = detail,
		)

		private val STATUS_CODE = Regex("^[1-5][0-9]{2}$")
		private val STATUS_CLASS = Regex("^[1-5]xx$")
	}
}
