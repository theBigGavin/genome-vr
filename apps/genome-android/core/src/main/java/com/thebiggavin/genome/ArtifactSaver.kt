package com.thebiggavin.genome

import java.io.File
import java.security.MessageDigest
import java.util.Base64

object ArtifactSaver {
    fun save(artifact: NodeArtifact, nodeID: String, directory: File): File {
        validateComponent(nodeID)
        validateComponent(artifact.fileName)
        val bytes = try {
            Base64.getDecoder().decode(artifact.contentBase64)
        } catch (error: IllegalArgumentException) {
            throw IllegalArgumentException("产物 Base64 内容无效", error)
        }
        require(bytes.size.toLong() == artifact.size) { "产物实际大小与记录不一致" }
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
            .joinToString("") { "%02x".format(it) }
        require("sha256:$digest" == artifact.contentHash) {
            "产物 SHA-256 与验收记录不一致，未保存"
        }
        val targetDirectory = File(File(directory, "Genome"), nodeID)
        if (!targetDirectory.isDirectory && !targetDirectory.mkdirs()) {
            throw IllegalStateException("无法创建应用私有产物目录")
        }
        val target = File(targetDirectory, artifact.fileName)
        target.writeBytes(bytes)
        return target
    }

    private fun validateComponent(value: String) {
        require(value.isNotEmpty() && value != "." && value != ".." &&
            !value.contains('/') && !value.contains('\\') && !value.contains('\u0000')) {
            "产物文件名不安全"
        }
    }
}
