package com.atomcode.jetbrains.i18n

import java.text.MessageFormat
import java.util.Properties
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse

class AtomCodeBundleTest {
    private fun load(name: String) = Properties().apply {
        AtomCodeBundleTest::class.java.getResourceAsStream("/messages/$name.properties")!!.use(::load)
    }

    private val english = load("AtomCodeBundle")
    private val chinese = load("AtomCodeBundle_zh")

    @Test
    fun `both languages have the same messages with the same values to fill in`() {
        assertEquals(english.keys, chinese.keys)
        for (key in english.stringPropertyNames()) {
            assertEquals(placeholders(english.getProperty(key)), placeholders(chinese.getProperty(key)), key)
        }
    }

    @Test
    fun `English messages carry no Chinese`() {
        for (key in english.stringPropertyNames()) {
            assertFalse(english.getProperty(key).any { it in '\u4e00'..'\u9fff' }, key)
        }
    }

    private fun placeholders(pattern: String): Int = MessageFormat(pattern).formatsByArgumentIndex.size
}
