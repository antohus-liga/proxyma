package org.proxyma.backend.organisation

import org.proxyma.backend.common.api.ApiError
import org.proxyma.backend.common.api.ApiException
import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.organisation.dto.OrgConfigResponse
import org.proxyma.backend.organisation.dto.OrgConfigUpdateRequest
import org.proxyma.backend.organisation.dto.OrgConfigUpdateResponse
import org.proxyma.backend.organisation.dto.OrgConfigUpdatedByResponse
import org.proxyma.backend.organisation.dto.OrgConfigValidationResponse
import org.proxyma.backend.security.ratelimit.RateLimitService
import org.proxyma.backend.user.UserRepository
import org.springframework.context.ApplicationEventPublisher
import org.springframework.http.HttpStatus
import org.springframework.stereotype.Service
import org.springframework.transaction.annotation.Transactional
import tools.jackson.databind.JsonNode
import tools.jackson.databind.ObjectMapper
import java.time.Clock
import java.time.Duration
import java.time.temporal.ChronoUnit
import java.util.UUID

@Service
class ConfigService(
	private val organisations: OrganisationRepository,
	private val users: UserRepository,
	private val validator: ConfigValidator,
	private val rateLimit: RateLimitService,
	private val properties: ProxymaProperties,
	private val objectMapper: ObjectMapper,
	private val events: ApplicationEventPublisher,
	private val clock: Clock,
) {

	data class SaveOutcome(
		val status: HttpStatus,
		val body: OrgConfigUpdateResponse,
		val decision: RateLimitService.Decision,
		val etagVersion: Int,
	)

	@Transactional(readOnly = true)
	fun get(userId: UUID, orgId: UUID): OrgConfigResponse {
		organisations.findForMember(orgId, userId) ?: throw notFound()
		val state = organisations.findConfigState(orgId) ?: throw notFound()
		val config = organisations.findConfig(orgId, state.latestVersion) ?: throw notFound()
		val updatedBy = config.createdByUserId?.let { authorId ->
			users.findById(authorId).orElse(null)?.let { author ->
				OrgConfigUpdatedByResponse(author.id, author.displayName)
			}
		}
		val rejection = config.rejectionJson?.let { raw ->
			runCatching { objectMapper.readTree(raw) }.getOrNull()
		}
		return OrgConfigResponse(
			version = config.version,
			publishedVersion = state.publishedVersion,
			appliedVersion = state.appliedVersion,
			status = statusOf(config, state),
			updatedAt = config.createdAt,
			updatedBy = updatedBy,
			rejection = rejection,
			config = objectMapper.readTree(config.documentJson),
		)
	}

	@Transactional(readOnly = true)
	fun validate(userId: UUID, orgId: UUID, request: OrgConfigUpdateRequest): OrgConfigValidationResponse {
		organisations.findForMember(orgId, userId) ?: throw notFound()
		val errors = validationErrors(request.config)
		return OrgConfigValidationResponse(valid = errors.isEmpty(), errors = errors)
	}

	@Transactional
	fun save(
		userId: UUID,
		orgId: UUID,
		ifMatch: String?,
		request: OrgConfigUpdateRequest,
	): SaveOutcome {
		// Membership comes before every other check so an outsider cannot probe
		// or burn the org's write budget.
		organisations.findForMember(orgId, userId) ?: throw notFound()
		if (ifMatch.isNullOrBlank()) {
			throw preconditionRequired()
		}
		val decision = rateLimit.enforce(
			scope = "config:write",
			subject = orgId.toString(),
			limit = properties.config.writeRateLimitPerMinute,
			window = Duration.ofMinutes(1),
		)

		val state = organisations.lockConfigState(orgId) ?: throw notFound()
		val expectedVersion = parseIfMatch(ifMatch) ?: throw preconditionFailed(state.latestVersion)
		if (state.latestVersion != expectedVersion) {
			throw preconditionFailed(state.latestVersion)
		}

		val document = request.config
		val errors = validationErrors(document)
		if (errors.isNotEmpty()) {
			throw validationFailed(errors)
		}
		val configNode = document!!

		val current = organisations.findConfig(orgId, state.latestVersion)
			?: throw IllegalStateException("Config version ${state.latestVersion} for org $orgId is missing")
		if (CanonicalJson.encode(objectMapper, objectMapper.readTree(current.documentJson)) ==
			CanonicalJson.encode(objectMapper, configNode)
		) {
			return SaveOutcome(
				status = HttpStatus.OK,
				body = OrgConfigUpdateResponse(current.version, statusOf(current, state)),
				decision = decision,
				etagVersion = current.version,
			)
		}

		val now = clock.instant().truncatedTo(ChronoUnit.MICROS)
		val newVersion = state.latestVersion + 1
		val normalizedJson = CanonicalJson.encode(objectMapper, configNode)
		organisations.insertConfig(
			id = UUID.randomUUID(),
			orgId = orgId,
			version = newVersion,
			schemaVersion = SUPPORTED_SCHEMA_VERSION,
			documentJson = normalizedJson,
			contentHash = DefaultProxyConfig.sha256(normalizedJson),
			source = "user",
			createdByUserId = userId,
			now = now,
		)
		check(organisations.advanceLatestVersion(orgId, state.latestVersion, newVersion, now)) {
			"Config state for org $orgId changed while holding its row lock"
		}
		events.publishEvent(OrgConfigSavedEvent(orgId = orgId, version = newVersion))
		return SaveOutcome(
			status = HttpStatus.ACCEPTED,
			body = OrgConfigUpdateResponse(version = newVersion, status = "pending"),
			decision = decision,
			etagVersion = newVersion,
		)
	}

	private fun validationErrors(document: JsonNode?): List<ApiError> =
		if (document == null || document.isNull) {
			listOf(ApiError("", "config must be a JSON object"))
		} else {
			validator.validate(document)
		}

	private fun statusOf(config: OrgConfigRecord, state: OrgConfigStateRecord): String =
		when {
			config.rejectedAt != null -> "rejected"
			state.appliedVersion == config.version -> "applied"
			else -> "pending"
		}

	private fun parseIfMatch(raw: String): Int? {
		var value = raw.trim()
		if (value.startsWith("W/")) {
			value = value.removePrefix("W/").trim()
		}
		if (value.length >= 2 && value.startsWith('"') && value.endsWith('"')) {
			value = value.substring(1, value.length - 1)
		}
		return value.toIntOrNull()?.takeIf { it >= 1 }
	}

	private fun validationFailed(errors: List<ApiError>) = ApiException(
		status = HttpStatus.UNPROCESSABLE_CONTENT,
		code = "VALIDATION_FAILED",
		message = "The request has ${errors.size} problem${if (errors.size == 1) "" else "s"}.",
		errors = errors,
	)

	private fun preconditionRequired() = ApiException(
		status = HttpStatus.PRECONDITION_REQUIRED,
		code = "PRECONDITION_REQUIRED",
		message = "If-Match is required when updating the config.",
	)

	private fun preconditionFailed(currentVersion: Int) = ApiException(
		status = HttpStatus.PRECONDITION_FAILED,
		code = "PRECONDITION_FAILED",
		message = "The config was changed by someone else.",
		headers = org.springframework.http.HttpHeaders().apply {
			setETag("\"$currentVersion\"")
		},
		extras = mapOf("current_version" to currentVersion),
	)

	private fun notFound() = ApiException(
		status = HttpStatus.NOT_FOUND,
		code = "NOT_FOUND",
		message = "The requested organisation does not exist.",
	)

	companion object {
		const val SUPPORTED_SCHEMA_VERSION = 1
	}
}
