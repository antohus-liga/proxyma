package org.proxyma.backend.organisation

import org.proxyma.backend.organisation.dto.CreateOrgRequest
import org.proxyma.backend.organisation.dto.OrganisationDetailResponse
import org.proxyma.backend.organisation.dto.OrganisationListResponse
import org.proxyma.backend.organisation.dto.OrganisationResponse
import org.proxyma.backend.security.ProxymaPrincipal
import org.springframework.http.HttpStatus
import org.springframework.security.core.annotation.AuthenticationPrincipal
import org.springframework.web.bind.annotation.GetMapping
import org.springframework.web.bind.annotation.PathVariable
import org.springframework.web.bind.annotation.PostMapping
import org.springframework.web.bind.annotation.RequestBody
import org.springframework.web.bind.annotation.RequestMapping
import org.springframework.web.bind.annotation.ResponseStatus
import org.springframework.web.bind.annotation.RestController
import java.util.UUID

@RestController
@RequestMapping("/api/v1/orgs")
class OrganisationController(
	private val organisations: OrganisationService,
) {

	@PostMapping
	@ResponseStatus(HttpStatus.CREATED)
	fun create(
		@AuthenticationPrincipal principal: ProxymaPrincipal,
		@RequestBody request: CreateOrgRequest,
	): OrganisationResponse = organisations.create(principal.userId, request)

	@GetMapping
	fun list(@AuthenticationPrincipal principal: ProxymaPrincipal): OrganisationListResponse =
		organisations.list(principal.userId)

	@GetMapping("/{orgId}")
	fun get(
		@AuthenticationPrincipal principal: ProxymaPrincipal,
		@PathVariable orgId: UUID,
	): OrganisationDetailResponse = organisations.get(principal.userId, orgId)
}
