package dev.pah.eddy

import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Intent
import android.os.Bundle
import android.widget.Toast
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity

// Performs the launcher shortcuts that shouldn't open the whole UI:
// Start/Pause/Stop all and Exit act on the download service's state;
// Raw link reads the clipboard, extracts a link with Eddy's own
// extractor, then asks which share target to hand it to (the same
// Preview / Download / Add popups a share opens). Add itself goes
// straight to MainActivity (see res/xml/shortcuts.xml).
class ShortcutActionActivity : AppCompatActivity() {

    // Raw link waits for onResume: Android only lets the foreground,
    // focused app read the clipboard, which this activity is not yet in
    // onCreate (the read comes back empty there).
    private var pendingRawLink = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        EddyNative.init(applicationContext)

        when (intent?.action) {
            Shortcuts.ACTION_START_ALL -> {
                EddyNative.resumeAll()
                Toast.makeText(this, R.string.shortcut_started_all, Toast.LENGTH_SHORT).show()
                refreshShortcuts()
                finish()
            }
            Shortcuts.ACTION_PAUSE_ALL -> {
                EddyNative.controlDownloads(0)
                Toast.makeText(this, R.string.shortcut_paused_all, Toast.LENGTH_SHORT).show()
                refreshShortcuts()
                finish()
            }
            Shortcuts.ACTION_STOP_ALL -> {
                EddyNative.controlDownloads(1)
                Toast.makeText(this, R.string.shortcut_stopped_all, Toast.LENGTH_SHORT).show()
                refreshShortcuts()
                finish()
            }
            Shortcuts.ACTION_EXIT -> {
                DownloadService.requestExit(this)
                finish()
            }
            Shortcuts.ACTION_RAW_LINK -> pendingRawLink = true
            else -> finish()
        }
    }

    override fun onResume() {
        super.onResume()
        if (pendingRawLink) {
            pendingRawLink = false
            // Posted so the window has focus by the time the clip is read.
            window.decorView.post { rawLink() }
        }
    }

    private fun refreshShortcuts() {
        // The counts settle a moment later; the service's own tick updates
        // the published list again, this just makes the tap feel immediate.
        Shortcuts.update(
            this,
            EddyNative.activeDownloads(),
            EddyNative.stoppedDownloads(),
        )
    }

    // Clipboard text -> first extracted link -> the share target chooser.
    private fun rawLink() {
        val clipboard = getSystemService(ClipboardManager::class.java)
        val raw = clipboard?.primaryClip
            ?.takeIf { it.itemCount > 0 }
            ?.getItemAt(0)
            ?.coerceToText(this)
            ?.toString()
        EddyNative.logLine("raw link: clipboard " + (raw?.length?.toString() ?: "null"))
        // Always asked (Rust logs the length and what it found), so an
        // empty clip and a linkless one read the same in app.log.
        val link = EddyNative.extractLink(raw ?: "")

        if (link.isNullOrBlank()) {
            Toast.makeText(this, R.string.no_links_found, Toast.LENGTH_SHORT).show()
            finish()
            return
        }

        val targets = arrayOf(
            getString(R.string.share_preview),
            getString(R.string.share_download),
            getString(R.string.share_add),
        )
        AlertDialog.Builder(this)
            .setTitle(R.string.shortcut_raw_choose)
            .setItems(targets) { _, which ->
                val alias = when (which) {
                    0 -> "PreviewShare"
                    1 -> "DownloadShare"
                    else -> "AddShare"
                }
                shareVia(alias, link)
            }
            .setOnDismissListener { finish() }
        .show()
    }

    // Launches one of the manifest's share aliases exactly as the system
    // share sheet would: ACTION_SEND text/plain with the link.
    private fun shareVia(alias: String, link: String) {
        val intent = Intent(Intent.ACTION_SEND).apply {
            type = "text/plain"
            putExtra(Intent.EXTRA_TEXT, link)
            component = ComponentName(packageName, "$packageName.$alias")
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        try {
            startActivity(intent)
        } catch (e: Exception) {
            Toast.makeText(this, R.string.cant_share, Toast.LENGTH_SHORT).show()
        }
    }
}
