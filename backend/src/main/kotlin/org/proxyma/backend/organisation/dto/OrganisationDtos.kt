package org.proxyma.backend.organisation.dto

import org.proxyma.backend.organisation.OrgState
import java.time.Instant
import java.util.UUID

data class CreateOrgRequest(
	val name: String,
)

data class OrganisationResponse(
	val id: UUID,
	val name: String,
	val role: String,
	val state: OrgState,
	val createdAt: Instant,
)

data class OrganisationListItemResponse(
	val id: UUID,
	val name: String,
	val role: String,
	val state: OrgState,
)

data class OrganisationListResponse(
	val items: List<OrganisationListItemResponse>,
)

data class OrganisationProxyResponse(
	val url: String?,
	val lastHeartbeatAt: Instant?,
	val runningConfigVersion: Int?,
)

data class OrganisationDetailResponse(
	val id: UUID,
	val name: String,
	val role: String,
	val state: OrgState,
	val proxy: OrganisationProxyResponse,
	val createdAt: Instant,
)
