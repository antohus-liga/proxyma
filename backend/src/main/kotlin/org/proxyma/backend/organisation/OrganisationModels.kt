package org.proxyma.backend.organisation

import java.time.Instant
import java.util.UUID

enum class OrgState {
	CREATING,
	STARTING,
	ONLINE,
	OFFLINE,
	DELETING,
}

data class OrganisationRecord(
	val id: UUID,
	val name: String,
	val state: OrgState,
	val containerId: String?,
	val containerName: String?,
	val proxyPort: Int?,
	val lastHeartbeatAt: Instant?,
	val runningConfigVersion: Int?,
	val createdAt: Instant,
	val updatedAt: Instant,
)

data class OrgMembershipView(
	val organisation: OrganisationRecord,
	val role: String,
)

data class OrgConfigRecord(
	val id: UUID,
	val orgId: UUID,
	val version: Int,
	val schemaVersion: Int,
	val documentJson: String,
	val contentHash: String,
	val source: String,
	val createdByUserId: UUID?,
	val createdAt: Instant,
	val rejectedAt: Instant?,
	val rejectionJson: String?,
)

data class OrgConfigStateRecord(
	val orgId: UUID,
	val latestVersion: Int,
	val publishedVersion: Int?,
	val appliedVersion: Int?,
	val updatedAt: Instant,
)

data class OrgCreatedEvent(
	val orgId: UUID,
	val ownerUserId: UUID,
)

data class OrgConfigSavedEvent(
	val orgId: UUID,
	val version: Int,
)
