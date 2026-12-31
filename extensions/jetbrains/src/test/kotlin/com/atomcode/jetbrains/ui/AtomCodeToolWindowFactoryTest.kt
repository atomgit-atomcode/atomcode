package com.atomcode.jetbrains.ui

import com.atomcode.jetbrains.i18n.AtomCodeBundle
import com.intellij.icons.AllIcons
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertSame

class AtomCodeToolWindowFactoryTest {
    @Test
    fun `primary title action opens session history`() {
        assertEquals(AtomCodeBundle.message("history.short"), PRIMARY_TITLE_ACTION_TEXT)
        assertEquals(AtomCodeBundle.message("history.open"), PRIMARY_TITLE_ACTION_DESCRIPTION)
    }

    @Test
    fun `primary title action uses history icon`() {
        val action = createPrimaryTitleAction()

        assertSame(AllIcons.General.History, action.templatePresentation.icon)
    }

    @Test
    fun `title actions put new tab before session history and settings`() {
        assertEquals(
            listOf(AtomCodeBundle.message("tab.newTitle"), AtomCodeBundle.message("history.short"), AtomCodeBundle.message("settings.title")),
            createTitleActions().map { it.templatePresentation.text },
        )
    }
}
