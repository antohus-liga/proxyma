package org.proxyma.backend.stream

import org.proxyma.backend.security.ProxymaPrincipal
import org.springframework.http.HttpHeaders
import org.springframework.http.MediaType
import org.springframework.http.ResponseEntity
import org.springframework.security.core.annotation.AuthenticationPrincipal
import org.springframework.web.bind.annotation.GetMapping
import org.springframework.web.bind.annotation.PathVariable
import org.springframework.web.bind.annotation.PostMapping
import org.springframework.web.bind.annotation.RequestMapping
import org.springframework.web.bind.annotation.RequestParam
import org.springframework.web.bind.annotation.RestController
import org.springframework.web.servlet.mvc.method.annotation.SseEmitter
import java.util.UUID

@RestController
@RequestMapping("/api/v1/orgs/{orgId}")
class OrgStreamController(
	private val streams: OrgStreamService,
) {

	@PostMapping("/stream/ticket")
	fun ticket(
		@AuthenticationPrincipal principal: ProxymaPrincipal,
		@PathVariable orgId: UUID,
	): ResponseEntity<StreamTicketResponse> {
		val outcome = streams.mintTicket(principal, orgId)
		val headers = HttpHeaders()
		outcome.decision.budgetHeaders().forEach { name, values ->
			values.firstOrNull()?.let { headers.add(name, it) }
		}
		return ResponseEntity.ok().headers(headers).body(outcome.ticket)
	}

	@GetMapping("/stream", produces = [MediaType.TEXT_EVENT_STREAM_VALUE])
	fun stream(
		@PathVariable orgId: UUID,
		@RequestParam(name = "ticket", required = false) ticket: String?,
		@RequestParam(name = "action", required = false) action: List<String>?,
		@RequestParam(name = "ip", required = false) ip: String?,
		@RequestParam(name = "status", required = false) status: String?,
	): SseEmitter = streams.open(orgId, ticket, action, ip, status)
}
