package org.proxyma.backend.organisation.dto

import org.proxyma.backend.common.api.ApiError
import tools.jackson.databind.JsonNode
import java.time.Instant
import java.util.UUID

data class OrgConfigUpdateRequest(
	val config: JsonNode? = null,
)

data class OrgConfigUpdatedByResponse(
	val userId: UUID,
	val displayName: String,
)

data class OrgConfigResponse(
	val version: Int,
	val publishedVersion: Int?,
	val appliedVersion: Int?,
	val status: String,
	val updatedAt: Instant,
	val updatedBy: OrgConfigUpdatedByResponse?,
	val rejection: JsonNode?,
	val config: JsonNode,
)

data class OrgConfigUpdateResponse(
	val version: Int,
	val status: String,
)

data class OrgConfigValidationResponse(
	val valid: Boolean,
	val errors: List<ApiError>,
)
