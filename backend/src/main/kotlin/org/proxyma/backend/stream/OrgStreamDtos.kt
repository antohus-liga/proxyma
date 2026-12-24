package org.proxyma.backend.stream

data class StreamTicketResponse(
	val ticket: String,
	val expiresIn: Long,
)
