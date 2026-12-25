package org.proxyma.backend.proxy

import java.util.UUID

/**
 * The backend's side of the NATS contract. The proxy owns the other side; this
 * interface keeps the lifecycle orchestration testable without requiring NATS.
 */
interface ProxyControlPlane {
	fun ensureTopology()

	fun ensureConfigConsumer(orgId: UUID)

	fun publishConfig(orgId: UUID, version: Int, schemaVersion: Int, documentJson: String)

	fun ensureSubscriptions(
		onAck: (subject: String, data: ByteArray) -> Unit,
		onHeartbeat: (subject: String, data: ByteArray) -> Unit,
	)

	fun ensureSubscriptions(
		onAck: (subject: String, data: ByteArray) -> Unit,
		onHeartbeat: (subject: String, data: ByteArray) -> Unit,
		onLog: (subject: String, data: ByteArray) -> Unit,
	) {
		ensureSubscriptions(onAck, onHeartbeat)
	}
}
