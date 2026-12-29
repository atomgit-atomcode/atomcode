package com.atomcode.jetbrains.ui

import com.atomcode.jetbrains.i18n.AtomCodeBundle
import com.atomcode.jetbrains.daemon.ConnectionState
import com.atomcode.jetbrains.services.AtomCodeProjectService
import com.intellij.openapi.project.Project
import com.intellij.openapi.wm.StatusBar
import com.intellij.openapi.wm.StatusBarWidget
import com.intellij.openapi.wm.StatusBarWidgetFactory
import com.intellij.util.Consumer
import java.awt.event.MouseEvent
import java.beans.PropertyChangeListener
import javax.swing.SwingUtilities

class AtomCodeStatusBarWidgetFactory : StatusBarWidgetFactory {
    override fun getId(): String = AtomCodeStatusBarWidget.ID

    override fun getDisplayName(): String = "AtomCode"

    override fun isAvailable(project: Project): Boolean = true

    override fun createWidget(project: Project): StatusBarWidget = AtomCodeStatusBarWidget(project)

    override fun disposeWidget(widget: StatusBarWidget) {
        widget.dispose()
    }

    override fun canBeEnabledOn(statusBar: StatusBar): Boolean = true
}

private class AtomCodeStatusBarWidget(private val project: Project) : StatusBarWidget, StatusBarWidget.TextPresentation {
    private val service = AtomCodeProjectService.getInstance(project)
    private var statusBar: StatusBar? = null
    private val listener = PropertyChangeListener {
        SwingUtilities.invokeLater {
            statusBar?.updateWidget(ID)
        }
    }

    init {
        service.addConnectionListener(listener)
    }

    override fun ID(): String = ID

    override fun install(statusBar: StatusBar) {
        this.statusBar = statusBar
    }

    override fun dispose() {
        service.removeConnectionListener(listener)
        statusBar = null
    }

    override fun getPresentation(): StatusBarWidget.WidgetPresentation = this

    override fun getText(): String =
        when (service.connectionState) {
            is ConnectionState.Ready -> "AtomCode"
            ConnectionState.Idle -> "AtomCode ○"
            ConnectionState.CheckingDaemon,
            ConnectionState.StartingDaemon,
            ConnectionState.Connecting,
            ConnectionState.SyncingProject,
            ConnectionState.CheckingProvider -> "AtomCode ..."
            is ConnectionState.SetupRequired,
            is ConnectionState.ProviderMissing,
            is ConnectionState.Error -> "AtomCode !"
        }

    override fun getTooltipText(): String =
        when (val state = service.connectionState) {
            is ConnectionState.Ready -> AtomCodeBundle.message("statusBar.ready", state.daemonVersion.toString())
            ConnectionState.Idle -> AtomCodeBundle.message("statusBar.idle")
            ConnectionState.CheckingDaemon -> AtomCodeBundle.message("statusBar.checking")
            ConnectionState.StartingDaemon -> AtomCodeBundle.message("statusBar.starting")
            ConnectionState.Connecting -> "AtomCode: Connecting..."
            ConnectionState.SyncingProject -> AtomCodeBundle.message("statusBar.syncing")
            ConnectionState.CheckingProvider -> AtomCodeBundle.message("statusBar.provider")
            is ConnectionState.SetupRequired -> AtomCodeBundle.message("statusBar.setup", state.reason)
            is ConnectionState.ProviderMissing -> AtomCodeBundle.message("statusBar.providerMissing")
            is ConnectionState.Error -> "AtomCode: ${state.message}"
        }

    override fun getAlignment(): Float = 0.5f

    override fun getClickConsumer(): Consumer<MouseEvent>? =
        Consumer {
            openAtomCodeChatTab(project)
        }

    companion object {
        const val ID = "AtomCodeStatus"
    }
}
