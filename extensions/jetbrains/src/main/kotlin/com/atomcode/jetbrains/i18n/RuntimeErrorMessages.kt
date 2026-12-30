package com.atomcode.jetbrains.i18n

import java.util.Locale

/**
 * Turns a runtime refusal into something a person can act on.
 *
 * A session has exactly one owning runtime at a time, so opening one that the
 * terminal (or the other IDE) currently holds fails with
 * "session ... is already in use in another window or editor" (older daemons:
 * "by another runtime"). It is replaced with this IDE's own explanation.
 */
internal object RuntimeErrorMessages {
    private val SESSION_IN_USE =
        Regex("""session\s+"?([0-9A-Za-z_-]+)"?\s+is already in use (?:by another runtime|in another window or editor)""")

    /** The same sentence from a daemon that runs in Chinese. */
    private val SESSION_IN_USE_ZH =
        Regex("""会话\s+"?([0-9A-Za-z_-]+)"?\s+(?:已被另一个运行环境使用|已在另一个窗口或编辑器中打开)""")

    fun friendly(message: String, locale: Locale = Locale.getDefault()): String {
        val held = SESSION_IN_USE.find(message) ?: SESSION_IN_USE_ZH.find(message)
        val id = held?.groupValues?.get(1) ?: return message
        return AtomCodeBundle.message(locale, "error.sessionInUse", id.take(8))
    }
}