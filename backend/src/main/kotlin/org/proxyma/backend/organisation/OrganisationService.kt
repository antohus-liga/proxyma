package org.proxyma.backend.organisation

import org.proxyma.backend.common.api.ApiError
import org.proxyma.backend.common.api.ApiException
import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.organisation.dto.CreateOrgRequest
import org.proxyma.backend.organisation.dto.OrganisationDetailResponse
import org.proxyma.backend.organisation.dto.OrganisationListItemResponse
import org.proxyma.backend.organisation.dto.OrganisationListResponse
import org.proxyma.backend.organisation.dto.OrganisationProxyResponse
import org.proxyma.backend.organisation.dto.OrganisationResponse
import org.springframework.context.ApplicationEventPublisher
import org.springframework.dao.DataIntegrityViolationException
import org.springframework.http.HttpStatus
import org.springframework.stereotype.Service
import org.springframework.transaction.annotation.Transactional
import java.time.Clock
import java.util.UUID

@Service
class OrganisationService(
	private val organisations: OrganisationRepository,
	private val defaultConfig: DefaultProxyConfig,
	private val properties: ProxymaProperties,
	private val events: ApplicationEventPublisher,
	private val clock: Clock,
) {

	@Transactional
	fun create(userId: UUID, request: CreateOrgRequest): OrganisationResponse {
		val name = validateName(request.name)
		if (organisations.hasOwnedOrg(userId)) {
			throw orgAlreadyOwned()
		}

		val now = clock.instant().truncatedTo(java.time.temporal.ChronoUnit.MICROS)
		val orgId = UUID.randomUUID()
		val state = OrgState.STARTING

		try {
			organisations.insertOrganisation(orgId, name, state, now)
			organisations.insertMembership(orgId, userId, ROLE_OWNER, now)
			organisations.insertConfig(
				id = UUID.randomUUID(),
				orgId = orgId,
				version = 1,
				schemaVersion = 1,
				documentJson = defaultConfig.documentJson,
				contentHash = defaultConfig.contentHash,
				source = "default",
				createdByUserId = null,
				now = now,
			)
			organisations.insertConfigState(orgId, latestVersion = 1, now = now)
		} catch (ex: DataIntegrityViolationException) {
			if (isOwnedOrgConstraint(ex)) {
				throw orgAlreadyOwned()
			}
			throw ex
		}

		events.publishEvent(OrgCreatedEvent(orgId = orgId, ownerUserId = userId))
		return OrganisationResponse(
			id = orgId,
			name = name,
			role = ROLE_OWNER,
			state = state,
			createdAt = now,
		)
	}

	fun list(userId: UUID): OrganisationListResponse =
		OrganisationListResponse(
			items = organisations.listForUser(userId).map { view ->
				OrganisationListItemResponse(
					id = view.organisation.id,
					name = view.organisation.name,
					role = view.role,
					state = view.organisation.state,
				)
			},
		)

	fun get(userId: UUID, orgId: UUID): OrganisationDetailResponse {
		val view = organisations.findForMember(orgId, userId) ?: throw orgNotFound()
		val org = view.organisation
		return OrganisationDetailResponse(
			id = org.id,
			name = org.name,
			role = view.role,
			state = org.state,
			proxy = OrganisationProxyResponse(
				url = org.proxyPort?.let { "http://${properties.proxy.publicHost}:$it" },
				lastHeartbeatAt = org.lastHeartbeatAt,
				runningConfigVersion = org.runningConfigVersion,
			),
			createdAt = org.createdAt,
		)
	}

	private fun validateName(rawName: String): String {
		val name = rawName.trim()
		if (name.isEmpty() || name.length > MAX_NAME_LENGTH) {
			throw ApiException(
				status = HttpStatus.UNPROCESSABLE_CONTENT,
				code = "VALIDATION_FAILED",
				message = "The request has 1 problem.",
				errors = listOf(ApiError("/name", "must be between 1 and $MAX_NAME_LENGTH characters")),
			)
		}
		return name
	}

	private fun isOwnedOrgConstraint(ex: Throwable): Boolean {
		var current: Throwable? = ex
		while (current != null) {
			if (current.message?.contains("org_memberships_one_owned_org_idx") == true) {
				return true
			}
			current = current.cause
		}
		return false
	}

	private fun orgAlreadyOwned() = ApiException(
		status = HttpStatus.CONFLICT,
		code = "ORG_ALREADY_OWNED",
		message = "You already own an organisation.",
	)

	private fun orgNotFound() = ApiException(
		status = HttpStatus.NOT_FOUND,
		code = "NOT_FOUND",
		message = "The requested organisation does not exist.",
	)

	companion object {
		const val ROLE_OWNER = "owner"
		private const val MAX_NAME_LENGTH = 64
	}
}
