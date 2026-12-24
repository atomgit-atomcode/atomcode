package com.atomcode.jetbrains.ui.message

import com.atomcode.jetbrains.i18n.AtomCodeBundle
import com.intellij.ide.plugins.PluginManagerCore
import com.intellij.openapi.application.ApplicationInfo
import com.intellij.openapi.extensions.PluginId
import com.intellij.util.ui.UIUtil
import java.awt.BorderLayout
import java.util.Locale
import javax.swing.BorderFactory
import javax.swing.JPanel
import javax.swing.JTextArea

/**
 * What the message area says when the IDE has no usable JCEF browser.
 *
 * The person sees why there are no messages, what to try, and a line naming the
 * versions involved, which is what a report of this problem needs.
 */
internal object MessageViewUnavailable {
    fun text(details: String, locale: Locale = Locale.getDefault()): String =
        listOf("title", "reason", "steps")
            .map { AtomCodeBundle.message(locale, "messageView.unavailable.$it") }
            .plus(AtomCodeBundle.message(locale, "messageView.unavailable.details") + "\n" + details)
            .joinToString("\n\n")

    fun sendTooltip(locale: Locale = Locale.getDefault()): String =
        AtomCodeBundle.message(locale, "messageView.unavailable.send")

    /** One fact per line. [cause] is null when the IDE itself reports no JCEF support. */
    fun details(
        cause: Throwable?,
        ide: String,
        plugin: String,
        property: (String) -> String? = System::getProperty,
    ): String = listOf(
        "IDE: $ide",
        "AtomCode: $plugin",
        "Runtime: ${property("java.vendor")} ${property("java.runtime.version")}",
        "OS: ${property("os.name")} ${property("os.version")} ${property("os.arch")}",
        "JCEF: " + (root(cause)?.let { "${it.javaClass.name}: ${it.message}" } ?: "JBCefApp.isSupported() = false"),
    ).joinToString("\n")

    /** Reflection wraps what really went wrong in an exception that says nothing. */
    private fun root(cause: Throwable?): Throwable? =
        generateSequence(cause) { it.cause }.take(10).lastOrNull()

    fun currentDetails(cause: Throwable?): String {
        val info = ApplicationInfo.getInstance()
        val plugin = PluginManagerCore.getPlugin(PluginId.getId("com.atomcode.jetbrains"))?.version
        return details(cause, "${info.fullApplicationName} (${info.build.asString()})", plugin ?: "?")
    }

    /** A read-only text area rather than a label: it wraps, and it can be copied. */
    fun panel(text: String): JPanel = JPanel(BorderLayout()).apply {
        isOpaque = false
        add(
            JTextArea(text).apply {
                isEditable = false
                isOpaque = false
                lineWrap = true
                wrapStyleWord = true
                font = UIUtil.getLabelFont()
                foreground = UIUtil.getLabelForeground()
                border = BorderFactory.createEmptyBorder(16, 16, 16, 16)
            },
            BorderLayout.CENTER,
        )
    }
}
