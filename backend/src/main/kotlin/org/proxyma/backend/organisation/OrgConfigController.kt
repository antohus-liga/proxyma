package org.proxyma.backend.organisation

import org.proxyma.backend.organisation.dto.OrgConfigResponse
import org.proxyma.backend.organisation.dto.OrgConfigUpdateRequest
import org.proxyma.backend.organisation.dto.OrgConfigUpdateResponse
import org.proxyma.backend.organisation.dto.OrgConfigValidationResponse
import org.proxyma.backend.security.ProxymaPrincipal
import org.springframework.http.HttpHeaders
import org.springframework.http.ResponseEntity
import org.springframework.security.core.annotation.AuthenticationPrincipal
import org.springframework.web.bind.annotation.GetMapping
import org.springframework.web.bind.annotation.PathVariable
import org.springframework.web.bind.annotation.PostMapping
import org.springframework.web.bind.annotation.PutMapping
import org.springframework.web.bind.annotation.RequestBody
import org.springframework.web.bind.annotation.RequestHeader
import org.springframework.web.bind.annotation.RequestMapping
import org.springframework.web.bind.annotation.RestController
import java.util.UUID

@RestController
@RequestMapping("/api/v1/orgs/{orgId}/config")
class OrgConfigController(
	private val configs: ConfigService,
) {

	@GetMapping
	fun get(
		@AuthenticationPrincipal principal: ProxymaPrincipal,
		@PathVariable orgId: UUID,
	): ResponseEntity<OrgConfigResponse> {
		val response = configs.get(principal.userId, orgId)
		return ResponseEntity.ok()
			.header(HttpHeaders.ETAG, "\"${response.version}\"")
			.body(response)
	}

	@PutMapping
	fun update(
		@AuthenticationPrincipal principal: ProxymaPrincipal,
		@PathVariable orgId: UUID,
		@RequestHeader(HttpHeaders.IF_MATCH, required = false) ifMatch: String?,
		@RequestBody request: OrgConfigUpdateRequest,
	): ResponseEntity<OrgConfigUpdateResponse> {
		val outcome = configs.save(principal.userId, orgId, ifMatch, request)
		val headers = HttpHeaders()
		outcome.decision.budgetHeaders().forEach { name, values ->
			values.firstOrNull()?.let { headers.add(name, it) }
		}
		headers.setETag("\"${outcome.etagVersion}\"")
		return ResponseEntity.status(outcome.status).headers(headers).body(outcome.body)
	}

	@PostMapping("/validate")
	fun validate(
		@AuthenticationPrincipal principal: ProxymaPrincipal,
		@PathVariable orgId: UUID,
		@RequestBody request: OrgConfigUpdateRequest,
	): OrgConfigValidationResponse = configs.validate(principal.userId, orgId, request)
}
