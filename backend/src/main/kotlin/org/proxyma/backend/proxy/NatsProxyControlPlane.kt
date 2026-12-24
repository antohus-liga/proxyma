package org.proxyma.backend.proxy

import io.nats.client.Connection
import io.nats.client.Dispatcher
import io.nats.client.JetStreamSubscription
import io.nats.client.Nats
import io.nats.client.Options
import io.nats.client.PushSubscribeOptions
import io.nats.client.api.AckPolicy
import io.nats.client.api.ConsumerConfiguration
import io.nats.client.api.DeliverPolicy
import io.nats.client.api.KeyValueConfiguration
import io.nats.client.api.ReplayPolicy
import io.nats.client.api.RetentionPolicy
import io.nats.client.api.StorageType
import io.nats.client.api.StreamConfiguration
import jakarta.annotation.PreDestroy
import org.proxyma.backend.config.ProxymaProperties
import org.slf4j.LoggerFactory
import org.springframework.stereotype.Component
import tools.jackson.databind.ObjectMapper
import tools.jackson.databind.node.ObjectNode
import java.time.Duration
import java.util.UUID

@Component
class NatsProxyControlPlane(
	private val properties: ProxymaProperties,
	private val objectMapper: ObjectMapper,
) : ProxyControlPlane {

	private val log = LoggerFactory.getLogger(javaClass)

	@Volatile
	private var connection: Connection? = null
	@Volatile
	private var topologyConnection: Connection? = null
	@Volatile
	private var subscriptionConnection: Connection? = null
	private var heartbeatDispatcher: Dispatcher? = null
	private var ackDispatcher: Dispatcher? = null
	private var ackSubscription: JetStreamSubscription? = null

	@Synchronized
	private fun connected(): Connection {
		val current = connection
		if (current != null && current.status != Connection.Status.CLOSED) {
			return current
		}
		if (current != null) {
			runCatching { current.close() }
		}
		val options = Options.builder()
			.server(properties.nats.url)
			.connectionName("proxyma-backend")
			.connectionTimeout(properties.nats.connectionTimeout)
			.maxReconnects(-1)
			.reconnectWait(properties.nats.reconnectWait)
			.build()
		val created = Nats.connect(options)
		connection = created
		topologyConnection = null
		subscriptionConnection = null
		return created
	}

	@Synchronized
	override fun ensureTopology() {
		val conn = connected()
		if (topologyConnection === conn) {
			return
		}
		val jsm = conn.jetStreamManagement()
		val desired = listOf(
			StreamConfiguration.builder()
				.name(CONFIG_STREAM)
				.subjects("org.*.config")
				.retentionPolicy(RetentionPolicy.Limits)
				.storageType(StorageType.File)
				.maxMessagesPerSubject(1L)
				.maxMsgSize(MAX_CONFIG_BYTES.toLong())
				.allowDirect(true)
				.build(),
			StreamConfiguration.builder()
				.name(ACK_STREAM)
				.subjects("org.*.config.ack")
				.retentionPolicy(RetentionPolicy.Limits)
				.storageType(StorageType.File)
				.maxAge(Duration.ofHours(1))
				.maxBytes(64L * 1024 * 1024)
				.build(),
			StreamConfiguration.builder()
				.name(LOG_STREAM)
				.subjects("org.*.logs")
				.retentionPolicy(RetentionPolicy.Limits)
				.storageType(StorageType.File)
				.maxAge(Duration.ofHours(24))
				.maxBytes(512L * 1024 * 1024)
				.build(),
			StreamConfiguration.builder()
				.name(EVENT_STREAM)
				.subjects("org.*.events.ban")
				.retentionPolicy(RetentionPolicy.Limits)
				.storageType(StorageType.File)
				.maxAge(Duration.ofDays(7))
				.maxBytes(256L * 1024 * 1024)
				.build(),
		)

		val existingStreams = jsm.streamNames.toSet()
		desired.forEach { config ->
			if (config.name in existingStreams) {
				jsm.updateStream(config)
			} else {
				jsm.addStream(config)
			}
		}

		if (BANS_BUCKET !in conn.keyValueManagement().bucketNames) {
			conn.keyValueManagement().create(
				KeyValueConfiguration.builder()
					.name(BANS_BUCKET)
					.storageType(StorageType.File)
					.maxHistoryPerKey(1)
					.maxValueSize(MAX_BAN_RECORD_BYTES)
					.build(),
			)
		}

		topologyConnection = conn
		log.info("NATS topology ready: streams {} and bucket {}", desired.map { it.name }, BANS_BUCKET)
	}

	@Synchronized
	override fun ensureConfigConsumer(orgId: UUID) {
		val conn = connected()
		val config = ConsumerConfiguration.builder()
			.durable(configConsumerName(orgId))
			.filterSubject("org.$orgId.config")
			.deliverPolicy(DeliverPolicy.LastPerSubject)
			.ackPolicy(AckPolicy.Explicit)
			.ackWait(Duration.ofSeconds(30))
			.maxAckPending(1L)
			.maxDeliver(10L)
			.replayPolicy(ReplayPolicy.Instant)
			.build()
		conn.jetStreamManagement().addOrUpdateConsumer(CONFIG_STREAM, config)
	}

	@Synchronized
	override fun publishConfig(orgId: UUID, version: Int, schemaVersion: Int, documentJson: String) {
		val conn = connected()
		val document = objectMapper.readTree(documentJson)
		if (!document.isObject) {
			throw IllegalArgumentException("Stored config document is not a JSON object")
		}
		val envelope: ObjectNode = objectMapper.createObjectNode()
		envelope.put("version", version)
		envelope.put("schema_version", schemaVersion)
		envelope.set("config", document)
		val payload = objectMapper.writeValueAsBytes(envelope)
		if (payload.size > MAX_CONFIG_BYTES) {
			throw IllegalArgumentException("Config envelope exceeds $MAX_CONFIG_BYTES bytes")
		}
		conn.jetStream().publish("org.$orgId.config", payload)
	}

	@Synchronized
	override fun ensureSubscriptions(
		onAck: (subject: String, data: ByteArray) -> Unit,
		onHeartbeat: (subject: String, data: ByteArray) -> Unit,
	) {
		val conn = connected()
		if (subscriptionConnection === conn) {
			return
		}
		// A new Connection object (after a closed connection was replaced) needs
		// fresh subscriptions. An in-place jnats reconnect keeps the same object
		// and restores its subscriptions automatically.
		if (subscriptionConnection != null) {
			runCatching { ackSubscription?.unsubscribe() }
			subscriptionConnection?.let { old ->
				heartbeatDispatcher?.let { dispatcher -> runCatching { old.closeDispatcher(dispatcher) } }
				ackDispatcher?.let { dispatcher -> runCatching { old.closeDispatcher(dispatcher) } }
			}
		}

		val nextHeartbeatDispatcher = conn.createDispatcher { message ->
			runCatching { onHeartbeat(message.subject, message.data ?: ByteArray(0)) }
				.onFailure { error -> log.warn("Rejected heartbeat handling failure: {}", error.message) }
		}
		nextHeartbeatDispatcher.subscribe("org.*.heartbeat")

		val nextAckDispatcher = conn.createDispatcher { }
		val ackConsumer = ConsumerConfiguration.builder()
			.durable(BACKEND_ACK_CONSUMER)
			.filterSubject("org.*.config.ack")
			.deliverPolicy(DeliverPolicy.New)
			.ackPolicy(AckPolicy.Explicit)
			.ackWait(Duration.ofSeconds(30))
			.build()
		val ackOptions = PushSubscribeOptions.builder()
			.stream(ACK_STREAM)
			.durable(BACKEND_ACK_CONSUMER)
			.configuration(ackConsumer)
			.build()
		val nextAckSubscription = conn.jetStream().subscribe(
			"org.*.config.ack",
			nextAckDispatcher,
			{ message ->
				try {
					onAck(message.subject, message.data ?: ByteArray(0))
					message.ack()
				} catch (error: Exception) {
					// No ack: the durable consumer redelivers after ack-wait.
					log.warn("Failed to process config ack; leaving it for redelivery: {}", error.message)
				}
			},
			false,
			ackOptions,
		)

		heartbeatDispatcher = nextHeartbeatDispatcher
		ackDispatcher = nextAckDispatcher
		ackSubscription = nextAckSubscription
		subscriptionConnection = conn
		conn.flush(properties.nats.connectionTimeout)
		log.info("Subscribed to config acks and heartbeats")
	}

	@PreDestroy
	fun close() {
		runCatching { ackSubscription?.unsubscribe() }
		connection?.let { conn ->
			heartbeatDispatcher?.let { dispatcher -> runCatching { conn.closeDispatcher(dispatcher) } }
			ackDispatcher?.let { dispatcher -> runCatching { conn.closeDispatcher(dispatcher) } }
			runCatching { conn.close() }
		}
	}

	companion object {
		const val CONFIG_STREAM = "CONFIG"
		const val ACK_STREAM = "ACKS"
		const val LOG_STREAM = "LOGS"
		const val EVENT_STREAM = "EVENTS"
		const val BANS_BUCKET = "BANS"
		const val BACKEND_ACK_CONSUMER = "backend_acks"
		const val MAX_CONFIG_BYTES = 1_048_576
		private const val MAX_BAN_RECORD_BYTES = 1_024L

		fun configConsumerName(orgId: UUID): String =
			ProxyContainerSpecFactory.configConsumerName(orgId)
	}
}
