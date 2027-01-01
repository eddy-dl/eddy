package dev.pah.eddy

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.view.View
import android.view.WindowInsetsController
import android.view.WindowManager
import android.webkit.MimeTypeMap
import android.widget.Toast
import androidx.core.content.FileProvider
import androidx.core.view.WindowCompat
import java.io.File
import androidx.annotation.Keep
import com.google.androidgamesdk.GameActivity

class MainActivity : GameActivity() {
    companion object {
        private const val REQUEST_CODE_FOLDER_PICKER = 1001
        private const val REQUEST_CODE_FILE_PICKER = 1002
        // A download to open (its record's id), from its "Downloaded"
        // notification.
        const val EXTRA_OPEN_DOWNLOAD = "open_download"
        // A site's browser check to pass (CloudflareActivity's url and
        // result file), from its notification: Eddy opens with the check
        // on top of it.
        const val EXTRA_CHECK_URL = "check_url"
        const val EXTRA_CHECK_RESULT = "check_result"
        // The launcher's static "Add" shortcut (res/xml/shortcuts.xml).
        const val ACTION_ADD = "dev.pah.eddy.action.ADD"

        init {
            System.loadLibrary("eddy")
        }
    }

    external fun onFilePicked(path: String, displayName: String)

    override fun onCreate(savedInstanceState: Bundle?) {
        // Before super.onCreate, which starts Rust (and Slint's fonts).
        SystemFont.apply(this)
        super.onCreate(savedInstanceState)

        // Edge to edge, like NativeActivity's window was: Slint pads the
        // content by the system bars itself (its safe-area insets).
        WindowCompat.setDecorFitsSystemWindows(window, false)
        RefreshRate.apply(this)

        // Draw under the camera cutout instead of letterboxing it. Slint 1.18+
        // already pads by the cutout inset, so letterboxing doubled the gap.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }

        DownloadService.askForNotifications(this)
        YtdlRuntime.start(this)
        DownloadService.mainAppOpen = true
        DownloadService.mainActivity = java.lang.ref.WeakReference(this)
        DownloadService.ping(this)
        openDownloadFrom(intent)
        openCheckFrom(intent)
        handleShortcutAction(intent)
    }

    // Opened again (it's single-task) from a "Downloaded" notification.
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        openDownloadFrom(intent)
        openCheckFrom(intent)
        handleShortcutAction(intent)
    }

    // The launcher's "Add" shortcut: open the Add-links sheet once the UI
    // is up (Rust keeps the request until then). Asked again from
    // onResume, and consumed once, so a later resume doesn't reopen it.
    private fun handleShortcutAction(intent: Intent?) {
        val action = intent?.action
        if (action != null && action != Intent.ACTION_MAIN) {
            EddyNative.logLine("main intent action=$action")
        }
        if (action == ACTION_ADD) {
            EddyNative.openAddLinks()
            intent?.action = Intent.ACTION_MAIN
        }
    }

    // A browser check's notification, which opens Eddy: the check goes
    // on top of it, so passing it lands back here. Once (the extras go,
    // so a recreated activity doesn't open it again).
    private fun openCheckFrom(intent: Intent?) {
        val url = intent?.getStringExtra(EXTRA_CHECK_URL) ?: return
        val result = intent.getStringExtra(EXTRA_CHECK_RESULT)
        intent.removeExtra(EXTRA_CHECK_URL)
        intent.removeExtra(EXTRA_CHECK_RESULT)
        startActivity(
            Intent(this, CloudflareActivity::class.java)
                .putExtra(CloudflareActivity.EXTRA_URL, url)
                .putExtra(CloudflareActivity.EXTRA_RESULT, result)
        )
    }

    // A "Downloaded" notification's download, opened as its card would be;
    // once (the extra goes, so a recreated activity doesn't open it again).
    private fun openDownloadFrom(intent: Intent?) {
        val id = intent?.getLongExtra(EXTRA_OPEN_DOWNLOAD, 0L) ?: 0L
        if (id == 0L) return
        intent?.removeExtra(EXTRA_OPEN_DOWNLOAD)
        EddyNative.openDownload(id)
    }

    override fun onDestroy() {
        DownloadService.mainAppOpen = false
        if (DownloadService.mainActivity?.get() === this) DownloadService.mainActivity = null
        // Not for a rotation or the like: only when it's really going.
        if (isFinishing) EddyNative.screenClosed()
        super.onDestroy()
    }

    override fun onStart() {
        super.onStart()
        DownloadService.mainAppVisible = true
    }

    override fun onStop() {
        DownloadService.mainAppVisible = false
        super.onStop()
    }

    // Back from the installer (or anywhere): pick up helper apps that were
    // installed or updated meanwhile.
    override fun onResume() {
        super.onResume()
        YtdlRuntime.start(this)
    }

    // Called from Rust: opens Android's installer for a downloaded helper
    // APK. The user decides whether to install it.
    @Keep
    fun installApk(path: String) {
        runOnUiThread {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !packageManager.canRequestPackageInstalls()) {
                // Android first needs the user to let Eddy open installers.
                Toast.makeText(this, getString(R.string.allow_installs), Toast.LENGTH_LONG).show()
                startActivity(Intent(android.provider.Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:$packageName")))
                return@runOnUiThread
            }
            try {
                val uri = FileProvider.getUriForFile(this, "$packageName.files", File(path))
                startActivity(
                    Intent(Intent.ACTION_VIEW)
                        .setDataAndType(uri, "application/vnd.android.package-archive")
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                )
            } catch (e: Exception) {
                Toast.makeText(this, getString(R.string.cant_open_file), Toast.LENGTH_LONG).show()
            }
        }
    }


    @Keep
    fun openFolderPicker() {
        runOnUiThread {
            val intent = Intent(this, FolderPickerActivity::class.java)
            startActivityForResult(intent, REQUEST_CODE_FOLDER_PICKER)
        }
    }

    // Called from Rust: hands a download to the download service.
    @Keep
    fun startDownload(url: String, backend: Int, format: String, filename: String, selectFiles: String, folder: String, settings: String) {
        runOnUiThread {
            DownloadService.start(this, url, backend, format, filename, selectFiles, folder, settings)
        }
    }

    @Keep fun hasAllFilesAccess(): Boolean = StorageAccess.granted(this)

    @Keep
    fun requestAllFilesAccess() {
        runOnUiThread { StorageAccess.request(this) }
    }

    // Called from Rust: opens a downloaded file in whichever app handles it.
    @Keep
    fun openFile(path: String) {
        runOnUiThread {
            val file = File(path)
            try {
                // A folder (a playlist's, a post's, a torrent's): in the
                // phone's file manager.
                if (file.isDirectory) {
                    openFolder(file)
                    return@runOnUiThread
                }
                // A copy in a picked folder is a document URI already.
                val content = path.startsWith("content://")
                val uri = if (content) android.net.Uri.parse(path)
                    else FileProvider.getUriForFile(this, "$packageName.files", file)
                val mime = (if (content) contentResolver.getType(uri) else null)
                    ?: MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.extension.lowercase()) ?: "*/*"
                val intent = Intent(Intent.ACTION_VIEW)
                    .setDataAndType(uri, mime)
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                startActivity(Intent.createChooser(intent, if (content) null else file.name))
            } catch (e: Exception) {
                // Missing file, a folder FileProvider can't share, or no app for it.
                Toast.makeText(this, getString(R.string.cant_open_file), Toast.LENGTH_LONG).show()
            }
        }
    }

    // Opens `relPath` ("sub/file.ext", inside the download's folder) in a
    // picked folder's copy of a download, `docUri`: the folder itself, or a
    // category folder it sits in (then it's one of that one's folders).
    // Found a name at a time among each document's children.
    fun openInFolder(docUri: String, relPath: String) {
        Thread {
            val found = try {
                val root = android.net.Uri.parse(docUri)
                val names = relPath.split('/').filter { it.isNotEmpty() }
                fun walk(from: android.net.Uri) = names.fold<String, android.net.Uri?>(from) { doc, name -> doc?.let { child(root, it, name) } }
                walk(root) ?: folders(root).firstNotNullOfOrNull { walk(it) }
            } catch (e: Exception) {
                android.util.Log.w("eddy", "couldn't find $relPath in $docUri", e)
                null
            }
            runOnUiThread {
                if (found != null) openFile(found.toString())
                else Toast.makeText(this, getString(R.string.file_missing), Toast.LENGTH_LONG).show()
            }
        }.start()
    }

    // `parent`'s folders.
    private fun folders(parent: android.net.Uri): List<android.net.Uri> {
        val children = android.provider.DocumentsContract.buildChildDocumentsUriUsingTree(
            parent, android.provider.DocumentsContract.getDocumentId(parent))
        val columns = arrayOf(
            android.provider.DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            android.provider.DocumentsContract.Document.COLUMN_MIME_TYPE)
        val found = mutableListOf<android.net.Uri>()
        contentResolver.query(children, columns, null, null, null)?.use {
            while (it.moveToNext()) {
                if (it.getString(1) == android.provider.DocumentsContract.Document.MIME_TYPE_DIR) {
                    found += android.provider.DocumentsContract.buildDocumentUriUsingTree(parent, it.getString(0))
                }
            }
        }
        return found
    }

    // `parent`'s child called `name` (under the tree `tree` was opened in).
    private fun child(tree: android.net.Uri, parent: android.net.Uri, name: String): android.net.Uri? {
        val children = android.provider.DocumentsContract.buildChildDocumentsUriUsingTree(
            tree, android.provider.DocumentsContract.getDocumentId(parent))
        val columns = arrayOf(
            android.provider.DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            android.provider.DocumentsContract.Document.COLUMN_DISPLAY_NAME)
        contentResolver.query(children, columns, null, null, null)?.use {
            while (it.moveToNext()) {
                if (it.getString(1) == name) return android.provider.DocumentsContract.buildDocumentUriUsingTree(tree, it.getString(0))
            }
        }
        return null
    }

    // Shares downloads: `paths` (newline-separated files or document URIs)
    // as attachments, with `text` (their links) alongside; or the text alone.
    fun shareItems(paths: String, text: String) {
        runOnUiThread {
            try {
                val uris = ArrayList(paths.lines().filter { it.isNotBlank() }.map { path ->
                    if (path.startsWith("content://")) android.net.Uri.parse(path)
                    else FileProvider.getUriForFile(this, "$packageName.files", File(path))
                })
                val intent = when (uris.size) {
                    0 -> Intent(Intent.ACTION_SEND).setType("text/plain")
                    1 -> Intent(Intent.ACTION_SEND).putExtra(Intent.EXTRA_STREAM, uris[0])
                        .setType(contentResolver.getType(uris[0]) ?: "*/*")
                    else -> Intent(Intent.ACTION_SEND_MULTIPLE).putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris)
                        .setType("*/*")
                }
                if (text.isNotBlank()) intent.putExtra(Intent.EXTRA_TEXT, text)
                if (uris.isNotEmpty()) {
                    // The receiving app may only read what's in the clip data.
                    val clip = android.content.ClipData.newRawUri(null, uris[0])
                    uris.drop(1).forEach { clip.addItem(android.content.ClipData.Item(it)) }
                    intent.clipData = clip
                    intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }
                startActivity(Intent.createChooser(intent, null))
            } catch (e: Exception) {
                android.util.Log.w("eddy", "couldn't share", e)
                Toast.makeText(this, getString(R.string.cant_share), Toast.LENGTH_LONG).show()
            }
        }
    }

    // Shared storage's folders have a document URI the system's Files app
    // (and most others) open as a folder.
    private fun openFolder(folder: File) {
        val root = android.os.Environment.getExternalStorageDirectory().absolutePath
        val rel = folder.absolutePath.removePrefix(root).trimStart('/')
        val uri = android.provider.DocumentsContract.buildDocumentUri("com.android.externalstorage.documents", "primary:$rel")
        val intent = Intent(Intent.ACTION_VIEW)
            .setDataAndType(uri, android.provider.DocumentsContract.Document.MIME_TYPE_DIR)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        try {
            startActivity(intent)
        } catch (e: Exception) {
            Toast.makeText(this, getString(R.string.saved_in_folder, folder.absolutePath.removePrefix(root)), Toast.LENGTH_LONG).show()
        }
    }

    // A .txt of links or a .torrent; the result goes to onFilePicked.
    @Keep
    // Deletes a download's copy in a picked folder (a document URI).
    fun deleteDocument(uri: String) {
        try {
            android.provider.DocumentsContract.deleteDocument(contentResolver, android.net.Uri.parse(uri))
        } catch (e: Exception) {
            runOnUiThread { Toast.makeText(this, getString(R.string.cant_delete_file), Toast.LENGTH_LONG).show() }
        }
    }

    // A web page, in the browser (Settings → About's links).
    fun openUrl(url: String) {
        runOnUiThread {
            try {
                startActivity(Intent(Intent.ACTION_VIEW, android.net.Uri.parse(url)))
            } catch (e: Exception) {
                Toast.makeText(this, url, Toast.LENGTH_LONG).show()
            }
        }
    }

    fun openFilePicker() {
        runOnUiThread {
            val intent = Intent(this, FilePickerActivity::class.java)
            startActivityForResult(intent, REQUEST_CODE_FILE_PICKER)
        }
    }

    // The same picker, on zips: a backup to restore (Settings → General).
    fun openBackupPicker() {
        runOnUiThread {
            val intent = Intent(this, FilePickerActivity::class.java).putExtra(FilePickerActivity.EXTRA_BACKUP, true)
            startActivityForResult(intent, REQUEST_CODE_FILE_PICKER)
        }
    }

    // Every setting, as JSON (a backup's; Eddy's are all strings).
    fun allPrefs(): String {
        val json = org.json.JSONObject()
        for ((key, value) in getSharedPreferences("app_prefs", MODE_PRIVATE).all) {
            if (value is String) {
                json.put(key, value)
            }
        }
        return json.toString()
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        
        if (requestCode == REQUEST_CODE_FOLDER_PICKER && resultCode == RESULT_OK && data != null) {
            val uriString = data.getStringExtra("uri") ?: return
            val displayPath = data.getStringExtra("displayPath") ?: "Unknown Folder"
            
            // Pass the safely parsed data back to your C++ layers
            EddyNative.folderSelected(uriString, displayPath)
        }

        if (requestCode == REQUEST_CODE_FILE_PICKER && resultCode == RESULT_OK && data != null) {
            val path = data.getStringExtra("path") ?: return
            onFilePicked(path, data.getStringExtra("name") ?: File(path).name)
        }
    }

    @Keep
    fun showToast(message: String) {
        runOnUiThread {
            Toast.makeText(this, message, Toast.LENGTH_LONG).show()
        }
    }

    // Called from Rust (kind: see Haptics).
    @Keep
    fun triggerHaptic(kind: Int) {
        runOnUiThread { Haptics.play(this, kind) }
    }

    @Keep
    fun updateSystemBarsAppearance(darkIconsFlag: Int) {
        val darkIcons = darkIconsFlag != 0
        
        runOnUiThread {
            window.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS)

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                val controller = window.insetsController
                if (controller != null) {
                    val lightFlags = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
                            WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
                    
                    val appearance = if (darkIcons) lightFlags else 0
                    controller.setSystemBarsAppearance(appearance, lightFlags)
                }
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                val decorView = window.decorView
                var flags = decorView.systemUiVisibility
                
                val lightStatus = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR
                val lightNav = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) 0x00000010 else 0
                val mask = lightStatus or lightNav

                flags = if (darkIcons) {
                    flags or mask
                } else {
                    flags and mask.inv()
                }
                decorView.systemUiVisibility = flags
            }
        }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
    }
}

