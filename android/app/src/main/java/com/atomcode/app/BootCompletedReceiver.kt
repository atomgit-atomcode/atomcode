package com.atomcode.app

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log

/**
 * Re-arms the schedule alarm when the process was not running.
 *
 * The alarm is the only thing that can bring the app back for a due scheduled
 * task, and the platform clears it on a reboot and when the app is force-stopped.
 * Every sweep re-arms the next alarm, but after a reboot nothing runs until
 * someone opens the app — which is exactly the case a scheduled task exists for.
 *
 * This receiver is that missing "someone": boot (and an app update, which also
 * restarts the process) starts the agent service; the daemon then sweeps its
 * task list and arms the next alarm. No decision lives here, the same split as
 * [ScheduleWakeReceiver].
 */
class BootCompletedReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val action = intent.action ?: return
        if (action != Intent.ACTION_BOOT_COMPLETED && action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        Log.i(TAG, "$action; re-arming the schedule alarm by starting the agent service")
        // The alarm can arrive before any activity exists in this process.
        ScheduleAlarm.attach(context)
        // `start` already catches Android 12's background foreground-service
        // restriction and logs it; boot and package-replaced are exempt from that
        // restriction, so the start is expected to succeed here.
        AgentService.start(context)
    }

    private companion object {
        const val TAG = "AtomCode"
    }
}
