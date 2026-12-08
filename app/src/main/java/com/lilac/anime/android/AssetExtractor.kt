package com.lilac.anime.android

import android.content.Context
import android.content.res.AssetManager
import java.io.File
import java.io.FileOutputStream

object AssetExtractor {
    private const val STAMP_NAME = ".lilac_extract_stamp"

    fun ensureExtracted(
        context: Context,
        assetSubdir: String,
        versionStamp: String,
        onStatus: (String) -> Unit
    ): File {
        val targetDir = File(context.filesDir, assetSubdir)
        val stampFile = File(targetDir, STAMP_NAME)
        if (stampFile.exists() && stampFile.readText().trim() == versionStamp) {
            DebugLog.d("LilacAssets") { "$assetSubdir up to date ($versionStamp)" }
            return targetDir
        }

        onStatus("앱 리소스 준비 중…")
        if (targetDir.exists()) {
            targetDir.deleteRecursively()
        }
        targetDir.mkdirs()

        val started = android.os.SystemClock.elapsedRealtime()
        copyAssetTree(context.assets, assetSubdir, targetDir)
        DebugLog.i("LilacAssets") { "$assetSubdir extracted in ${android.os.SystemClock.elapsedRealtime() - started} ms ($versionStamp)" }
        stampFile.writeText(versionStamp)
        return targetDir
    }

    private fun copyAssetTree(assets: AssetManager, assetPath: String, destDir: File) {
        val list = assets.list(assetPath) ?: return
        if (list.isEmpty()) {
            destDir.parentFile?.mkdirs()
            assets.open(assetPath).use { input ->
                FileOutputStream(destDir).use { output ->
                    val buf = ByteArray(16384)
                    while (true) {
                        val read = input.read(buf)
                        if (read <= 0) break
                        output.write(buf, 0, read)
                    }
                }
            }
        } else {
            destDir.mkdirs()
            for (name in list) {
                copyAssetTree(assets, "$assetPath/$name", File(destDir, name))
            }
        }
    }
}
