package org.proxyma.backend.security

import java.util.UUID

data class ProxymaPrincipal(
	val userId: UUID,
	val email: String,
	val displayName: String,
	val platformAdmin: Boolean,
	/** Refresh-token family ID from the access token's `sid` claim. */
	val sessionId: UUID? = null,
	val tokenVersion: Int = 0,
)
