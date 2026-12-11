package com.lilac.anime.android

import android.Manifest
import android.app.Activity
import android.content.ClipData
import android.content.ContentUris
import android.content.ContentValues
import android.content.Intent
import android.content.pm.PackageManager
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.util.Log
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * 자막 내보내기 (the Rust side picks and makes the files): saving them to the phone's Download folder, or handing
 * them to the share menu, where Drive's "Drive에 저장" takes them.
 */
object SubtitleExport {
    private const val TAG = "LilacSubtitleExport"

    /** The folder the Rust side writes the files to share into (FileProvider's res/xml/export_paths.xml). */
    private fun exportDir(activity: Activity): File = File(activity.cacheDir, "tmp/export").canonicalFile

    /** Only files of the app's own folders (or shared storage the downloads may be in) are read. */
    private fun readable(activity: Activity, file: File): Boolean {
        val path = file.canonicalPath
        val roots = listOfNotNull(activity.filesDir, activity.cacheDir, activity.getExternalFilesDir(null), Environment.getExternalStorageDirectory())
        return file.isFile && roots.any { path.startsWith(it.canonicalPath + File.separator) }
    }

    private fun mimeOf(name: String): String =
        if (name.endsWith(".zip", ignoreCase = true)) "application/zip" else "application/octet-stream"

    /** /files/save {files: [{path, dir, name}]}: each to Download/<dir>/<name>, a file there by that name replaced. */
    fun save(activity: Activity, body: JSONObject): JSONObject {
        val files = body.optJSONArray("files") ?: JSONArray()
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q &&
            ContextCompat.checkSelfPermission(activity, Manifest.permission.WRITE_EXTERNAL_STORAGE) != PackageManager.PERMISSION_GRANTED
        ) {
            activity.runOnUiThread { ActivityCompat.requestPermissions(activity, arrayOf(Manifest.permission.WRITE_EXTERNAL_STORAGE), 41) }
            return JSONObject().put("error", "저장 권한을 허용한 뒤 다시 눌러 주세요.")
        }
        val saved = JSONArray()
        for (i in 0 until files.length()) {
            val item = files.optJSONObject(i) ?: continue
            val source = File(item.optString("path"))
            val dir = item.optString("dir").split('/').filter { it.isNotBlank() && it != "." && it != ".." }.joinToString("/")
            val name = item.optString("name").replace('/', ' ')
            if (dir.isEmpty() || name.isBlank() || !readable(activity, source)) {
                Log.w(TAG, "not saved: ${source.path}")
                continue
            }
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) saveToMediaStore(activity, source, dir, name)
                else saveToFolder(activity, source, dir, name)
                saved.put("Download/$dir/$name")
            } catch (e: Exception) {
                Log.w(TAG, "save failed: $name", e)
                return JSONObject().put("error", "저장하지 못했어요: ${e.message ?: e.javaClass.simpleName}").put("saved", saved)
            }
        }
        return JSONObject().put("saved", saved)
    }

    private fun saveToMediaStore(activity: Activity, source: File, dir: String, name: String) {
        val resolver = activity.contentResolver
        val collection = MediaStore.Downloads.EXTERNAL_CONTENT_URI
        val relative = "${Environment.DIRECTORY_DOWNLOADS}/$dir/"
        // A file this app saved there before (the only kind it can see) is written over.
        val existing = resolver.query(
            collection,
            arrayOf(MediaStore.MediaColumns._ID),
            "${MediaStore.MediaColumns.RELATIVE_PATH}=? AND ${MediaStore.MediaColumns.DISPLAY_NAME}=?",
            arrayOf(relative, name),
            null,
        )?.use { cursor -> if (cursor.moveToFirst()) ContentUris.withAppendedId(collection, cursor.getLong(0)) else null }
        val uri: Uri = existing ?: resolver.insert(collection, ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, name)
            put(MediaStore.MediaColumns.RELATIVE_PATH, relative)
            put(MediaStore.MediaColumns.MIME_TYPE, mimeOf(name))
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }) ?: error("저장 공간에 파일을 만들지 못했어요")
        try {
            (resolver.openOutputStream(uri, "wt") ?: error("파일을 열지 못했어요")).use { out -> source.inputStream().use { it.copyTo(out) } }
        } catch (e: Exception) {
            if (existing == null) resolver.delete(uri, null, null)
            throw e
        }
        if (existing == null) resolver.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
    }

    @Suppress("DEPRECATION")
    private fun saveToFolder(activity: Activity, source: File, dir: String, name: String) {
        val target = File(File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), dir), name)
        target.parentFile?.mkdirs()
        source.inputStream().use { input -> target.outputStream().use { input.copyTo(it) } }
        MediaScannerConnection.scanFile(activity, arrayOf(target.absolutePath), null, null)
    }

    /** /files/share {paths, title}: the share menu for files of the export folder. */
    fun share(activity: Activity, body: JSONObject): JSONObject {
        val dir = exportDir(activity)
        val paths = body.optJSONArray("paths") ?: JSONArray()
        val authority = "${activity.packageName}.files"
        val uris = ArrayList<Uri>()
        for (i in 0 until paths.length()) {
            val file = File(paths.optString(i)).canonicalFile
            if (!file.isFile || !file.path.startsWith(dir.path + File.separator)) {
                Log.w(TAG, "not shared: ${file.path}")
                continue
            }
            uris.add(FileProvider.getUriForFile(activity, authority, file))
        }
        if (uris.isEmpty()) return JSONObject().put("error", "보낼 파일이 없어요.")
        val intent = if (uris.size == 1) {
            Intent(Intent.ACTION_SEND).apply {
                type = mimeOf(uris[0].lastPathSegment ?: "")
                putExtra(Intent.EXTRA_STREAM, uris[0])
            }
        } else {
            Intent(Intent.ACTION_SEND_MULTIPLE).apply {
                type = "*/*"
                putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris)
            }
        }
        intent.clipData = ClipData.newRawUri("", uris[0]).also { clip -> uris.drop(1).forEach { clip.addItem(ClipData.Item(it)) } }
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        val chooser = Intent.createChooser(intent, body.optString("title").ifBlank { "자막 보내기" })
        activity.runOnUiThread {
            try {
                activity.startActivity(chooser)
            } catch (e: Exception) {
                Log.w(TAG, "share menu failed", e)
            }
        }
        return JSONObject().put("ok", true)
    }
}
