package com.atomcode.app

import android.content.Context
import java.io.File

/**
 * Where the session log lives: the app's private tree (default) or shared
 * storage.
 *
 * Private is the default because a session log *is* the whole conversation, and
 * `/storage/emulated/0` is readable by every app holding storage access. Sharing
 * is the explicit choice — it is what lets a daemon started by hand read the
 * same history.
 *
 * There are **two** markers because the choice has two directions. The host
 * reads them before pinning the session root, and writes the resolved one back
 * on every start, so this switch always shows what the running process actually
 * chose:
 *
 *  * `sessions-private` — keep it private, even when a shared history exists;
 *  * `sessions-shared`  — put it in the shared workspace, as asked;
 *  * neither            — the host's default: private, unless the shared
 *                         workspace already holds a history written by an older
 *                         build, in which case that history keeps being read.
 */
object SessionsLocation {
    private const val PRIVATE_MARKER = "sessions-private"
    private const val SHARED_MARKER = "sessions-shared"

    /**
     * Whether sessions are currently kept app-private.
     *
     * Three-way, mirroring `resolve_sessions_dir` on the Rust side: with neither
     * marker the host defaults to private *unless* the shared workspace already
     * holds a history written by an older build, in which case it keeps reading
     * that one. Reporting the marker alone would show "private" while the runtime
     * was still writing to shared storage.
     */
    fun isPrivate(context: Context): Boolean = when {
        marker(context, PRIVATE_MARKER).exists() -> true
        marker(context, SHARED_MARKER).exists() -> false
        else -> !sharedHistoryExists()
    }

    /** Whether the shared workspace already holds a `.sessions` written by an old build. */
    private fun sharedHistoryExists(): Boolean {
        val shared = File(android.os.Environment.getExternalStorageDirectory(), "AtomCode")
        return File(shared, ".sessions").let { dir ->
            dir.isDirectory && (dir.list()?.isNotEmpty() == true)
        }
    }

    /**
     * Move the session root. Takes effect on the next process start: the host
     * pins the root once, before the runtime exists, so a running app keeps the
     * directory it started with.
     *
     * Both directions write a marker. Turning sharing *off* cannot be "delete a
     * file": the absent state is already the default, and the shared marker is
     * the only thing that says otherwise — deleting it would leave the app
     * private while the switch showed "not private".
     */
    fun setPrivate(context: Context, private: Boolean) {
        val (keep, stale) = if (private) {
            marker(context, PRIVATE_MARKER) to marker(context, SHARED_MARKER)
        } else {
            marker(context, SHARED_MARKER) to marker(context, PRIVATE_MARKER)
        }
        keep.parentFile?.mkdirs()
        keep.writeText("1")
        stale.delete()
    }

    private fun marker(context: Context, name: String): File =
        File(File(context.filesDir, "atomcode"), name)
}
