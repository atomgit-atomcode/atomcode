package com.atomcode.jetbrains.ui.message

import java.util.Locale
import kotlin.test.Test
import kotlin.test.assertContains
import kotlin.test.assertEquals
import kotlin.test.assertFalse

class MessageViewUnavailableTest {
    @Test
    fun `the notice explains itself in the person's language and keeps the details`() {
        for ((locale, title) in listOf(
            Locale.SIMPLIFIED_CHINESE to "AtomCode 无法在当前 IDE 中显示消息",
            Locale.US to "AtomCode cannot show messages in this IDE",
        )) {
            val text = MessageViewUnavailable.text("IDE: test", locale)
            assertEquals(title, text.lines().first())
            assertContains(text, "\n2. ")
            assertContains(text, "Choose Boot Java Runtime for the IDE")
            assertEquals("IDE: test", text.lines().last())
        }
        assertFalse(MessageViewUnavailable.sendTooltip(Locale.SIMPLIFIED_CHINESE).isBlank())
    }

    @Test
    fun `the details name the versions and the cause`() {
        val property = { name: String -> "<$name>" }
        val failed = MessageViewUnavailable.details(
            NoClassDefFoundError("com/intellij/ui/jcef/JBCefApp"),
            "IntelliJ IDEA 2025.3.1",
            "5.3.1",
            property,
        )
        assertContains(failed, "IDE: IntelliJ IDEA 2025.3.1")
        assertContains(failed, "AtomCode: 5.3.1")
        assertContains(failed, "Runtime: <java.vendor> <java.runtime.version>")
        assertContains(failed, "JCEF: java.lang.NoClassDefFoundError: com/intellij/ui/jcef/JBCefApp")
        val wrapped = java.lang.reflect.InvocationTargetException(IllegalStateException("no browser"))
        assertContains(
            MessageViewUnavailable.details(wrapped, "", "", property),
            "JCEF: java.lang.IllegalStateException: no browser",
        )
        assertContains(
            MessageViewUnavailable.details(null, "", "", property),
            "JCEF: JBCefApp.isSupported() = false",
        )
    }
}
