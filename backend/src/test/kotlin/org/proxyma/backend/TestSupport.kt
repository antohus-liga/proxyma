package org.proxyma.backend

import org.springframework.http.MediaType
import org.springframework.web.servlet.mvc.method.annotation.ResponseBodyEmitter
import org.springframework.web.servlet.mvc.method.annotation.SseEmitter
import java.lang.reflect.Proxy
import java.time.Clock
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.time.ZoneOffset
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/** A clock tests can move forward without sleeping. */
class MutableClock(
	private var current: Instant,
	private val zone: ZoneId = ZoneOffset.UTC,
) : Clock() {

	@Synchronized
	override fun getZone(): ZoneId = zone

	@Synchronized
	override fun withZone(zone: ZoneId): Clock = MutableClock(current, zone)

	@Synchronized
	override fun instant(): Instant = current

	@Synchronized
	fun advance(duration: Duration) {
		current = current.plus(duration)
	}

	@Synchronized
	fun set(instant: Instant) {
		current = instant
	}
}

/**
 * Initializes an [SseEmitter] with a recording [ResponseBodyEmitter.Handler,
 * capturing the assembled SSE chunks and exposing completion callbacks. Spring
 * only invokes those callbacks when the servlet response finishes, so tests
 * can trigger them explicitly to simulate a client disconnect.
 */
class SseRecorder : AutoCloseable {

	private val lock = Any()
	private val text = StringBuilder()
	private val pieces = mutableListOf<Pair<String, MediaType?>>()
	private val completedLatch = CountDownLatch(1)
	private val completedCount = AtomicInteger()

	@Volatile
	var completionCallback: Runnable? = null
		internal set
	@Volatile
	var timeoutCallback: Runnable? = null
		internal set
	@Volatile
	var errorCallback: java.util.function.Consumer<Throwable>? = null
		internal set
	@Volatile
	var failure: Throwable? = null
		private set

	val raw: String
		get() = synchronized(lock) { text.toString() }

	val chunks: List<Pair<String, MediaType?>>
		get() = synchronized(lock) { pieces.toList() }

	val completeCount: Int
		get() = completedCount.get()

	fun isComplete(): Boolean = completedCount.get() > 0

	fun awaitComplete(timeout: Duration = Duration.ofSeconds(5)): Boolean =
		completedLatch.await(timeout.toMillis(), TimeUnit.MILLISECONDS)

	fun awaitRaw(timeout: Duration = Duration.ofSeconds(5), predicate: (String) -> Boolean): String {
		val deadline = System.nanoTime() + timeout.toNanos()
		while (System.nanoTime() < deadline) {
			val current = raw
			if (predicate(current)) {
				return current
			}
			Thread.sleep(20)
		}
		val current = raw
		check(predicate(current)) { "Timed out waiting for SSE output. Captured:\n$current" }
		return current
	}

	fun triggerTimeout() {
		timeoutCallback?.run()
	}

	fun triggerError(error: Throwable) {
		errorCallback?.accept(error)
	}

	fun triggerCompletion() {
		completionCallback?.run()
	}

	@Suppress("UNCHECKED_CAST")
	fun initialize(emitter: SseEmitter) {
		val handlerClass = Class.forName(
			"org.springframework.web.servlet.mvc.method.annotation.ResponseBodyEmitter\$Handler",
		)
		val handler = Proxy.newProxyInstance(handlerClass.classLoader, arrayOf(handlerClass)) { _, method, args ->
			when (method.name) {
				"send" -> {
					if (args != null && args.isNotEmpty()) {
						if (args.size == 1) {
							recordChunkSet(args[0])
						} else {
							record(args[0], args[1] as? MediaType)
						}
					}
					null
				}
				"complete" -> {
					completedCount.incrementAndGet()
					completedLatch.countDown()
					null
				}
				"completeWithError" -> {
					failure = args?.get(0) as? Throwable
					completedCount.incrementAndGet()
					completedLatch.countDown()
					null
				}
				"onTimeout" -> {
					timeoutCallback = args?.get(0) as? Runnable
					null
				}
				"onError" -> {
					errorCallback = args?.get(0) as? java.util.function.Consumer<Throwable>
					null
				}
				"onCompletion" -> {
					completionCallback = args?.get(0) as? Runnable
					null
				}
				else -> null
			}
		}
		val initialize = ResponseBodyEmitter::class.java.getDeclaredMethod("initialize", handlerClass)
		initialize.isAccessible = true
		initialize.invoke(emitter, handler)
	}

	private fun recordChunkSet(value: Any?) {
		when (value) {
			is Set<*> -> value.forEach { item ->
				val data = item?.javaClass?.getMethod("getData")?.invoke(item)
				val media = item?.javaClass?.getMethod("getMediaType")?.invoke(item) as? MediaType
				record(data, media)
			}
			else -> record(value, null)
		}
	}

	private fun record(value: Any?, mediaType: MediaType?) {
		val rendered = value?.toString() ?: "null"
		synchronized(lock) {
			text.append(rendered)
			pieces += rendered to mediaType
		}
	}

	override fun close() = Unit
}
