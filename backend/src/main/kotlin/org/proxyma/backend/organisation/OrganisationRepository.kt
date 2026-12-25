package org.proxyma.backend.organisation

import org.springframework.jdbc.core.namedparam.MapSqlParameterSource
import org.springframework.jdbc.core.namedparam.NamedParameterJdbcTemplate
import org.springframework.stereotype.Repository
import org.springframework.transaction.annotation.Transactional
import java.sql.ResultSet
import java.time.Instant
import java.util.UUID

@Repository
class OrganisationRepository(
	private val jdbc: NamedParameterJdbcTemplate,
) {

	fun insertOrganisation(
		id: UUID,
		name: String,
		state: OrgState,
		now: Instant,
	) {
		jdbc.update(
			"""
			INSERT INTO organisations (id, name, state, created_at, updated_at)
			VALUES (:id, :name, :state, :now, :now)
			""".trimIndent(),
			mapOf(
				"id" to id,
				"name" to name,
				"state" to state.name,
				"now" to java.sql.Timestamp.from(now),
			),
		)
	}

	fun insertMembership(orgId: UUID, userId: UUID, role: String, now: Instant) {
		jdbc.update(
			"""
			INSERT INTO org_memberships (org_id, user_id, role, joined_at)
			VALUES (:orgId, :userId, :role, :now)
			""".trimIndent(),
			mapOf(
				"orgId" to orgId,
				"userId" to userId,
				"role" to role,
				"now" to java.sql.Timestamp.from(now),
			),
		)
	}

	fun insertConfig(
		id: UUID,
		orgId: UUID,
		version: Int,
		schemaVersion: Int,
		documentJson: String,
		contentHash: String,
		source: String,
		createdByUserId: UUID?,
		now: Instant,
	) {
		jdbc.update(
			"""
			INSERT INTO org_configs (
			    id, org_id, version, schema_version, document, content_hash,
			    source, created_by_user_id, created_at
			) VALUES (
			    :id, :orgId, :version, :schemaVersion, CAST(:document AS jsonb),
			    :contentHash, :source, :createdByUserId, :now
			)
			""".trimIndent(),
			MapSqlParameterSource()
				.addValue("id", id)
				.addValue("orgId", orgId)
				.addValue("version", version)
				.addValue("schemaVersion", schemaVersion)
				.addValue("document", documentJson)
				.addValue("contentHash", contentHash)
				.addValue("source", source)
				.addValue("createdByUserId", createdByUserId)
				.addValue("now", java.sql.Timestamp.from(now)),
		)
	}

	fun insertConfigState(orgId: UUID, latestVersion: Int, now: Instant) {
		jdbc.update(
			"""
			INSERT INTO org_config_state (org_id, latest_version, updated_at)
			VALUES (:orgId, :latestVersion, :now)
			""".trimIndent(),
			mapOf(
				"orgId" to orgId,
				"latestVersion" to latestVersion,
				"now" to java.sql.Timestamp.from(now),
			),
		)
	}

	fun hasOwnedOrg(userId: UUID): Boolean =
		jdbc.queryForObject(
			"SELECT EXISTS (SELECT 1 FROM org_memberships WHERE user_id = :userId AND role = 'owner')",
			mapOf("userId" to userId),
			Boolean::class.java,
		) == true

	fun listForUser(userId: UUID): List<OrgMembershipView> =
		jdbc.query(
			"""
			SELECT o.id, o.name, o.state, o.container_id, o.container_name, o.proxy_port,
			       o.last_heartbeat_at, o.running_config_version, o.created_at, o.updated_at,
			       m.role
			FROM org_memberships m
			JOIN organisations o ON o.id = m.org_id
			WHERE m.user_id = :userId
			ORDER BY o.created_at, o.id
			""".trimIndent(),
			mapOf("userId" to userId),
		) { rs, _ ->
			OrgMembershipView(
				organisation = rs.orgRecord(),
				role = rs.getString("role"),
			)
		}

	fun findForMember(orgId: UUID, userId: UUID): OrgMembershipView? =
		jdbc.query(
			"""
			SELECT o.id, o.name, o.state, o.container_id, o.container_name, o.proxy_port,
			       o.last_heartbeat_at, o.running_config_version, o.created_at, o.updated_at,
			       m.role
			FROM organisations o
			JOIN org_memberships m ON m.org_id = o.id
			WHERE o.id = :orgId AND m.user_id = :userId
			""".trimIndent(),
			mapOf("orgId" to orgId, "userId" to userId),
		) { rs, _ ->
			OrgMembershipView(
				organisation = rs.orgRecord(),
				role = rs.getString("role"),
			)
		}.singleOrNull()

	fun findById(orgId: UUID): OrganisationRecord? =
		jdbc.query(
			"""
			SELECT id, name, state, container_id, container_name, proxy_port,
			       last_heartbeat_at, running_config_version, created_at, updated_at
			FROM organisations
			WHERE id = :orgId
			""".trimIndent(),
			mapOf("orgId" to orgId),
		) { rs, _ -> rs.orgRecord() }.singleOrNull()

	/**
	 * Orgs whose proxy container needs to be present or started. ONLINE orgs
	 * are left alone here; a missing container loses its heartbeat and moves to
	 * OFFLINE, at which point the next pass recreates it.
	 */
	fun findForReconciliation(): List<OrganisationRecord> =
		jdbc.query(
			"""
			SELECT id, name, state, container_id, container_name, proxy_port,
			       last_heartbeat_at, running_config_version, created_at, updated_at
			FROM organisations
			WHERE state IN ('CREATING', 'STARTING', 'OFFLINE')
			ORDER BY created_at, id
			""".trimIndent(),
		) { rs, _ -> rs.orgRecord() }

	fun findPendingPublish(): List<OrgConfigStateRecord> =
		jdbc.query(
			"""
			SELECT s.org_id, s.latest_version, s.published_version, s.applied_version, s.updated_at
			FROM org_config_state s
			JOIN organisations o ON o.id = s.org_id
			WHERE o.state <> 'DELETING'
			  AND (s.published_version IS NULL OR s.published_version < s.latest_version)
			ORDER BY o.created_at, o.id
			""".trimIndent(),
		) { rs, _ ->
			OrgConfigStateRecord(
				orgId = rs.getObject("org_id", UUID::class.java),
				latestVersion = rs.getInt("latest_version"),
				publishedVersion = rs.getIntOrNull("published_version"),
				appliedVersion = rs.getIntOrNull("applied_version"),
				updatedAt = rs.instant("updated_at"),
			)
		}

	fun findConfig(orgId: UUID, version: Int): OrgConfigRecord? =
		jdbc.query(
			"""
			SELECT id, org_id, version, schema_version, document::text AS document,
			       content_hash, source, created_by_user_id, created_at,
			       rejected_at, rejection::text AS rejection
			FROM org_configs
			WHERE org_id = :orgId AND version = :version
			""".trimIndent(),
			mapOf("orgId" to orgId, "version" to version),
		) { rs, _ ->
			OrgConfigRecord(
				id = rs.getObject("id", UUID::class.java),
				orgId = rs.getObject("org_id", UUID::class.java),
				version = rs.getInt("version"),
				schemaVersion = rs.getInt("schema_version"),
				documentJson = rs.getString("document"),
				contentHash = rs.getString("content_hash"),
				source = rs.getString("source"),
				createdByUserId = rs.getObject("created_by_user_id", UUID::class.java),
				createdAt = rs.instant("created_at"),
				rejectedAt = rs.instantOrNull("rejected_at"),
				rejectionJson = rs.getString("rejection"),
			)
		}.singleOrNull()

	fun lockConfigState(orgId: UUID): OrgConfigStateRecord? =
		jdbc.query(
			"""
			SELECT org_id, latest_version, published_version, applied_version, updated_at
			FROM org_config_state
			WHERE org_id = :orgId
			FOR UPDATE
			""".trimIndent(),
			mapOf("orgId" to orgId),
		) { rs, _ ->
			OrgConfigStateRecord(
				orgId = rs.getObject("org_id", UUID::class.java),
				latestVersion = rs.getInt("latest_version"),
				publishedVersion = rs.getIntOrNull("published_version"),
				appliedVersion = rs.getIntOrNull("applied_version"),
				updatedAt = rs.instant("updated_at"),
			)
		}.singleOrNull()

	fun advanceLatestVersion(orgId: UUID, expectedLatest: Int, newVersion: Int, now: Instant): Boolean =
		jdbc.update(
			"""
			UPDATE org_config_state
			SET latest_version = :newVersion, updated_at = :now
			WHERE org_id = :orgId AND latest_version = :expectedLatest
			""".trimIndent(),
			mapOf(
				"orgId" to orgId,
				"expectedLatest" to expectedLatest,
				"newVersion" to newVersion,
				"now" to java.sql.Timestamp.from(now),
			),
		) == 1

	fun findConfigState(orgId: UUID): OrgConfigStateRecord? =
		jdbc.query(
			"""
			SELECT org_id, latest_version, published_version, applied_version, updated_at
			FROM org_config_state
			WHERE org_id = :orgId
			""".trimIndent(),
			mapOf("orgId" to orgId),
		) { rs, _ ->
			OrgConfigStateRecord(
				orgId = rs.getObject("org_id", UUID::class.java),
				latestVersion = rs.getInt("latest_version"),
				publishedVersion = rs.getIntOrNull("published_version"),
				appliedVersion = rs.getIntOrNull("applied_version"),
				updatedAt = rs.instant("updated_at"),
			)
		}.singleOrNull()

	@Transactional
	fun allocateProxyPort(
		orgId: UUID,
		start: Int,
		end: Int,
		excluded: Set<Int>,
		now: Instant,
	): Int? {
		require(start in 1..65535 && end in start..65535) {
			"Proxy port range must be between 1 and 65535 and start must not exceed end"
		}
		// Port allocation is rare. A transaction-scoped advisory lock serialises
		// the range scan so two concurrent orgs cannot pick the same free port.
		jdbc.queryForList("SELECT pg_advisory_xact_lock(:key)", mapOf("key" to PORT_LOCK_KEY))
		val existing = jdbc.query(
			"SELECT proxy_port FROM organisations WHERE id = :orgId AND proxy_port IS NOT NULL",
			mapOf("orgId" to orgId),
		) { rs, _ -> rs.getInt(1) }.firstOrNull()
		if (existing != null) {
			return existing
		}
		val used = jdbc.queryForList(
			"SELECT proxy_port FROM organisations WHERE proxy_port IS NOT NULL",
			emptyMap<String, Any>(),
			Int::class.java,
		).toSet()
		val port = (start..end).firstOrNull { it !in used && it !in excluded } ?: return null
		val updated = jdbc.update(
			"""
			UPDATE organisations
			SET proxy_port = :port, updated_at = :now
			WHERE id = :orgId AND proxy_port IS NULL
			""".trimIndent(),
			mapOf(
				"port" to port,
				"orgId" to orgId,
				"now" to java.sql.Timestamp.from(now),
			),
		)
		check(updated == 1) { "Organisation $orgId disappeared while allocating a proxy port" }
		return port
	}

	fun releaseProxyPort(orgId: UUID, now: Instant) {
		jdbc.update(
			"""
			UPDATE organisations
			SET proxy_port = NULL, updated_at = :now
			WHERE id = :orgId AND state <> 'DELETING'
			""".trimIndent(),
			mapOf("orgId" to orgId, "now" to java.sql.Timestamp.from(now)),
		)
	}

	fun updateContainer(
		orgId: UUID,
		containerId: String,
		containerName: String,
		state: OrgState,
		now: Instant,
	) {
		jdbc.update(
			"""
			UPDATE organisations
			SET container_id = :containerId, container_name = :containerName,
			    state = :state, updated_at = :now
			WHERE id = :orgId AND state <> 'DELETING'
			""".trimIndent(),
			mapOf(
				"containerId" to containerId,
				"containerName" to containerName,
				"state" to state.name,
				"orgId" to orgId,
				"now" to java.sql.Timestamp.from(now),
			),
		)
	}

	fun markPublished(orgId: UUID, version: Int, now: Instant): Boolean =
		jdbc.update(
			"""
			UPDATE org_config_state
			SET published_version = GREATEST(COALESCE(published_version, 0), :version),
			    updated_at = :now
			WHERE org_id = :orgId
			  AND :version <= latest_version
			  AND (published_version IS NULL OR published_version < :version)
			""".trimIndent(),
			mapOf(
				"orgId" to orgId,
				"version" to version,
				"now" to java.sql.Timestamp.from(now),
			),
		) > 0

	@Transactional
	fun recordApplied(orgId: UUID, version: Int, now: Instant): Boolean {
		// An ack can arrive before the publisher's markPublished UPDATE commits.
		// Receiving it proves the proxy got the version, so published_version is
		// advanced alongside applied_version instead of rejecting the ack.
		val updated = jdbc.update(
			"""
			UPDATE org_config_state
			SET applied_version = GREATEST(COALESCE(applied_version, 0), :version),
			    published_version = GREATEST(COALESCE(published_version, 0), :version),
			    updated_at = :now
			WHERE org_id = :orgId
			  AND :version <= latest_version
			  AND (applied_version IS NULL OR applied_version < :version)
			""".trimIndent(),
			mapOf(
				"orgId" to orgId,
				"version" to version,
				"now" to java.sql.Timestamp.from(now),
			),
		) > 0
		if (updated) {
			jdbc.update(
				"""
				UPDATE org_configs
				SET rejected_at = NULL, rejection = NULL
				WHERE org_id = :orgId AND version = :version
				""".trimIndent(),
				mapOf("orgId" to orgId, "version" to version),
			)
			jdbc.update(
				"""
				UPDATE organisations
				SET running_config_version = GREATEST(COALESCE(running_config_version, 0), :version),
				    updated_at = :now
				WHERE id = :orgId AND state <> 'DELETING'
				""".trimIndent(),
				mapOf(
					"orgId" to orgId,
					"version" to version,
					"now" to java.sql.Timestamp.from(now),
				),
			)
		}
		return updated
	}

	fun recordRejection(orgId: UUID, version: Int, rejectionJson: String, now: Instant): Boolean =
		jdbc.update(
			"""
			UPDATE org_configs c
			SET rejected_at = :now, rejection = CAST(:rejection AS jsonb)
			WHERE c.org_id = :orgId
			  AND c.version = :version
			  AND c.rejected_at IS NULL
			  AND c.version > COALESCE(
			      (SELECT s.applied_version FROM org_config_state s WHERE s.org_id = :orgId),
			      0
			  )
			""".trimIndent(),
			mapOf(
				"orgId" to orgId,
				"version" to version,
				"rejection" to rejectionJson,
				"now" to java.sql.Timestamp.from(now),
			),
		) > 0

	@Transactional
	fun recordHeartbeat(orgId: UUID, configVersion: Int, now: Instant): Boolean {
		val updatedOrg = jdbc.update(
			"""
			UPDATE organisations o
			SET state = 'ONLINE',
			    last_heartbeat_at = :now,
			    running_config_version = CASE
			        WHEN :configVersion <= COALESCE(
			            (SELECT s.latest_version FROM org_config_state s WHERE s.org_id = o.id),
			            0
			        ) AND :configVersion > COALESCE(o.running_config_version, -1)
			        THEN :configVersion
			        ELSE o.running_config_version
			    END,
			    updated_at = :now
			WHERE o.id = :orgId AND o.state <> 'DELETING'
			""".trimIndent(),
			mapOf(
				"orgId" to orgId,
				"configVersion" to configVersion,
				"now" to java.sql.Timestamp.from(now),
			),
		) > 0
		if (!updatedOrg) {
			return false
		}

		// A heartbeat is periodic proof of the config version the proxy is
		// running. If the corresponding ack was lost, catch applied_version up
		// to that version (bounded by the latest saved version) so the editor
		// does not stay pending while the overview reports it running.
		val healed = jdbc.update(
			"""
			UPDATE org_config_state
			SET applied_version = GREATEST(COALESCE(applied_version, 0), :configVersion),
			    published_version = GREATEST(COALESCE(published_version, 0), :configVersion),
			    updated_at = :now
			WHERE org_id = :orgId
			  AND :configVersion > 0
			  AND :configVersion <= latest_version
			  AND (applied_version IS NULL OR applied_version < :configVersion)
			""".trimIndent(),
			mapOf(
				"orgId" to orgId,
				"configVersion" to configVersion,
				"now" to java.sql.Timestamp.from(now),
			),
		) > 0
		if (healed) {
			jdbc.update(
				"""
				UPDATE org_configs
				SET rejected_at = NULL, rejection = NULL
				WHERE org_id = :orgId AND version = :version
				""".trimIndent(),
				mapOf("orgId" to orgId, "version" to configVersion),
			)
		}
		return true
	}

	fun markStaleOffline(cutoff: Instant, now: Instant): Int =
		markStaleOfflineIds(cutoff, now).size

	fun markStaleOfflineIds(cutoff: Instant, now: Instant): List<UUID> =
		jdbc.queryForList(
			"""
			UPDATE organisations
			SET state = 'OFFLINE', updated_at = :now
			WHERE state IN ('ONLINE', 'STARTING')
			  AND COALESCE(last_heartbeat_at, created_at) < :cutoff
			RETURNING id
			""".trimIndent(),
			mapOf(
				"cutoff" to java.sql.Timestamp.from(cutoff),
				"now" to java.sql.Timestamp.from(now),
			),
			UUID::class.java,
		).filterNotNull()

	private fun ResultSet.orgRecord(): OrganisationRecord =
		OrganisationRecord(
			id = getObject("id", UUID::class.java),
			name = getString("name"),
			state = OrgState.valueOf(getString("state")),
			containerId = getString("container_id"),
			containerName = getString("container_name"),
			proxyPort = getIntOrNull("proxy_port"),
			lastHeartbeatAt = instantOrNull("last_heartbeat_at"),
			runningConfigVersion = getIntOrNull("running_config_version"),
			createdAt = instant("created_at"),
			updatedAt = instant("updated_at"),
		)

	private fun ResultSet.instant(column: String): Instant =
		getTimestamp(column).toInstant()

	private fun ResultSet.instantOrNull(column: String): Instant? =
		getTimestamp(column)?.toInstant()

	private fun ResultSet.getIntOrNull(column: String): Int? {
		val value = getInt(column)
		return if (wasNull()) null else value
	}

	companion object {
		private const val PORT_LOCK_KEY = 0x50524F58594D41L
	}
}
