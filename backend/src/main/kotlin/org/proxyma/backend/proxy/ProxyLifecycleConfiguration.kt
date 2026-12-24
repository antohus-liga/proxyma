package org.proxyma.backend.proxy

import org.proxyma.backend.config.ProxymaProperties
import org.springframework.context.annotation.Bean
import org.springframework.context.annotation.Configuration
import org.springframework.scheduling.annotation.EnableScheduling
import org.springframework.scheduling.concurrent.ThreadPoolTaskExecutor
import com.github.dockerjava.core.DefaultDockerClientConfig
import com.github.dockerjava.core.DockerClientImpl
import com.github.dockerjava.httpclient5.ApacheDockerHttpClient
import com.github.dockerjava.api.DockerClient
import java.util.concurrent.Executor

@Configuration
@EnableScheduling
class ProxyLifecycleConfiguration {

	@Bean(destroyMethod = "close")
	fun dockerClient(properties: ProxymaProperties): DockerClient {
		val config = DefaultDockerClientConfig.createDefaultConfigBuilder()
			.withDockerHost(properties.docker.host)
			.build()
		val httpClient = ApacheDockerHttpClient.Builder()
			.dockerHost(config.dockerHost)
			.sslConfig(config.sslConfig)
			.maxConnections(16)
			.connectionTimeout(properties.docker.connectTimeout)
			.responseTimeout(properties.docker.responseTimeout)
			.build()
		return DockerClientImpl.getInstance(config, httpClient)
	}

	@Bean(name = ["proxyLifecycleExecutor"])
	fun proxyLifecycleExecutor(): ThreadPoolTaskExecutor =
		ThreadPoolTaskExecutor().apply {
			corePoolSize = 1
			maxPoolSize = 2
			queueCapacity = 100
			setThreadNamePrefix("proxy-lifecycle-")
			setWaitForTasksToCompleteOnShutdown(true)
			setAwaitTerminationSeconds(10)
			initialize()
		}
}
