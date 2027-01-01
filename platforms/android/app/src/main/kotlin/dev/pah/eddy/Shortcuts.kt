package dev.pah.eddy

import android.content.Context
import android.content.Intent
import android.content.pm.ShortcutInfo
import android.content.pm.ShortcutManager
import android.graphics.drawable.Icon
import android.os.Build

// The launcher's long-press menu. Two static shortcuts are declared in
// res/xml/shortcuts.xml (Add, Raw link); the stateful actions here are
// dynamic: Start all when something is stopped, Pause/Stop all and Exit
// only while downloads are active. The download service calls update()
// every couple of seconds; the published list only changes when the
// counts do.
object Shortcuts {
    const val ACTION_ADD = "dev.pah.eddy.action.ADD"
    const val ACTION_RAW_LINK = "dev.pah.eddy.action.RAW_LINK"
    const val ACTION_START_ALL = "dev.pah.eddy.action.START_ALL"
    const val ACTION_PAUSE_ALL = "dev.pah.eddy.action.PAUSE_ALL"
    const val ACTION_STOP_ALL = "dev.pah.eddy.action.STOP_ALL"
    const val ACTION_EXIT = "dev.pah.eddy.action.EXIT"

    private const val ID_START = "start_all"
    private const val ID_PAUSE = "pause_all"
    private const val ID_STOP = "stop_all"
    private const val ID_EXIT = "exit"

    // The last published "active/stopped" pair, so the service's frequent
    // ticks don't keep replacing the shortcuts.
    @Volatile
    private var publishedSignature = ""

    fun update(context: Context, active: Int, stopped: Int) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N_MR1) return
        val signature = "$active/$stopped"
        if (signature == publishedSignature) return
        publishedSignature = signature

        val manager = context.getSystemService(ShortcutManager::class.java) ?: return
        val shortcuts = mutableListOf<ShortcutInfo>()
        val rank = intArrayOf(0)

        fun add(id: String, label: String, icon: Int, action: String) {
            shortcuts += ShortcutInfo.Builder(context, id)
                .setShortLabel(label)
                .setLongLabel(label)
                .setIcon(Icon.createWithResource(context, icon))
                .setIntent(actionIntent(context, action))
                .setRank(rank[0]++)
                .build()
        }

        // Start all first when there is something stopped, even while
        // downloads also run (a failed one among active ones).
        if (stopped > 0) {
            add(ID_START, context.getString(R.string.shortcut_start_all),
                R.drawable.ic_shortcut_start, ACTION_START_ALL)
        }
        if (active > 0) {
            add(ID_PAUSE, context.getString(R.string.pause_all),
                R.drawable.ic_shortcut_pause, ACTION_PAUSE_ALL)
            add(ID_STOP, context.getString(R.string.stop_all),
                R.drawable.ic_shortcut_stop, ACTION_STOP_ALL)
            add(ID_EXIT, context.getString(R.string.exit),
                R.drawable.ic_shortcut_exit, ACTION_EXIT)
        }

        try {
            manager.setDynamicShortcuts(shortcuts)
        } catch (e: Exception) {
            // Some launchers/ROMs limit or disable dynamic shortcuts; the
            // static Add/Raw link ones still work.
            publishedSignature = ""
        }
    }

    // The intent every dynamic shortcut fires: the transparent action
    // activity, which performs it and closes.
    fun actionIntent(context: Context, action: String): Intent =
        Intent(context, ShortcutActionActivity::class.java)
            .setAction(action)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
}
