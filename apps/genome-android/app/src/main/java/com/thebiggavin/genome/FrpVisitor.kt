package com.thebiggavin.genome

import frpmobile.Frpmobile
import frpmobile.Visitor
import java.io.IOException
import java.net.Proxy
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import okhttp3.OkHttpClient
import okhttp3.Request
import org.json.JSONObject

interface FrpVisitor {
    suspend fun start(profile: NodeProfile, secret: String, frpsToken: String?): String
    suspend fun stop()
}

class GoFrpVisitor : FrpVisitor {
    private val lock = Any()
    private var current: Visitor? = null

    override suspend fun start(profile: NodeProfile, secret: String, frpsToken: String?): String =
        withContext(Dispatchers.IO) {
            stop()
            val payload = JSONObject()
                .put("serverAddress", profile.frpsHost)
                .put("serverPort", profile.frpsPort)
                .put("serverName", profile.serverName)
                .put("secretKey", secret)
                .put("bindPort", profile.visitorPort)
            if (!frpsToken.isNullOrEmpty()) payload.put("authToken", frpsToken)
            val visitor = Frpmobile.newVisitor(payload.toString())
            visitor.start()
            synchronized(lock) { current = visitor }
            try {
                waitUntilReady(visitor)
            } catch (error: Throwable) {
                visitor.stop()
                synchronized(lock) { current = null }
                throw error
            }
        }

    override suspend fun stop() = withContext(Dispatchers.IO) {
        val visitor = synchronized(lock) {
            val old = current
            current = null
            old
        }
        visitor?.stop()
        Unit
    }

    private suspend fun waitUntilReady(visitor: Visitor): String {
        val url = visitor.localURL()
        val client = OkHttpClient.Builder()
            .proxy(Proxy.NO_PROXY)
            .callTimeout(2, TimeUnit.SECONDS)
            .build()
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(15)
        while (System.nanoTime() < deadline) {
            val message = visitor.lastError()
            if (!message.isNullOrEmpty()) throw IOException(message)
            try {
                client.newCall(Request.Builder().url("$url/v1/version").build()).execute().use {
                    if (it.code == 200) return url
                }
            } catch (_: IOException) {
                // 启动期间端口尚未监听时只在剩余预算内重试。
            }
            delay(150)
        }
        throw IOException("STCP visitor 在 15 秒内未就绪")
    }
}
