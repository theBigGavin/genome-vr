package com.thebiggavin.genome

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

class ProfileStore(context: Context) {
    private val preferences = context.getSharedPreferences("genome.node", Context.MODE_PRIVATE)

    fun load(): NodeRegistry {
        preferences.getString("registry", null)?.let {
            return GenomeJson.decodeFromString(NodeRegistry.serializer(), it)
        }
        preferences.getString("profile", null)?.let {
            val profile = GenomeJson.decodeFromString(NodeProfile.serializer(), it)
            return NodeRegistry(listOf(profile), profile.id)
        }
        return NodeRegistry()
    }

    fun save(registry: NodeRegistry) {
        preferences.edit()
            .putString("registry", GenomeJson.encodeToString(NodeRegistry.serializer(), registry))
            .apply()
    }
}

class CommandDraftStore(context: Context) {
    private val preferences = context.getSharedPreferences("genome.command.drafts", Context.MODE_PRIVATE)

    fun load(nodeID: String): CommandDraft? = preferences.getString(nodeID, null)?.let {
        runCatching { GenomeJson.decodeFromString(CommandDraft.serializer(), it) }.getOrNull()
    }

    fun save(draft: CommandDraft) {
        val stored = preferences.edit().putString(
            draft.nodeID,
            GenomeJson.encodeToString(CommandDraft.serializer(), draft),
        ).commit()
        check(stored) { "无法持久化命令草稿" }
    }

    fun clear(nodeID: String) {
        preferences.edit().remove(nodeID).apply()
    }
}

class CredentialStore(context: Context) {
    private val preferences: SharedPreferences =
        context.getSharedPreferences("genome.credentials", Context.MODE_PRIVATE)

    fun set(value: String, account: String) {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key(account))
        val encrypted = cipher.doFinal(value.toByteArray(Charsets.UTF_8))
        preferences.edit().putString(account, Base64.encodeToString(cipher.iv + encrypted, Base64.NO_WRAP)).apply()
    }

    fun get(account: String): String? {
        val stored = preferences.getString(account, null) ?: return null
        val bytes = Base64.decode(stored, Base64.NO_WRAP)
        require(bytes.size > 12) { "Keystore 凭据格式无效" }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(account), GCMParameterSpec(128, bytes.copyOfRange(0, 12)))
        return String(cipher.doFinal(bytes.copyOfRange(12, bytes.size)), Charsets.UTF_8)
    }

    private fun key(account: String): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        val alias = "genome-" + java.security.MessageDigest.getInstance("SHA-256")
            .digest(account.toByteArray()).joinToString("") { "%02x".format(it) }
        store.getKey(alias, null)?.let { return it as SecretKey }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        generator.init(
            KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build()
        )
        return generator.generateKey()
    }

    companion object {
        fun gatewayAccount(nodeID: String) = "gateway:$nodeID"
        fun frpAccount(nodeID: String) = "frp-secret:$nodeID"
        fun frpsAuthAccount(nodeID: String) = "frps-auth:$nodeID"
    }
}
