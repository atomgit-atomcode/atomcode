package com.atomcode.app

import android.annotation.SuppressLint
import android.app.AlertDialog
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.os.Environment
import android.os.IBinder
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.provider.Settings
import android.speech.RecognizerIntent
import android.util.Log
import java.io.File
import java.io.IOException
import org.json.JSONArray
import org.json.JSONObject
import android.view.ViewGroup
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.core.content.FileProvider
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.webkit.WebViewAssetLoader

/**
 * The whole UI: a `WebView` pointed at the loopback server.
 *
 * That is deliberate. The front end is the existing `webui` bundle embedded in
 * the daemon (Preact + the same `dist/` a desktop browser gets), so there is no
 * second UI to keep in sync — a webui fix reaches the phone by rebuilding the
 * `.so`, and nothing here changes.
 *
 * The page needs `http://127.0.0.1:<port>/?token=...`. Cleartext to loopback is
 * allowed by `network_security_config.xml`; the token is exchanged for an
 * HttpOnly cookie by the index route, exactly as in a browser.
 */
class MainActivity : ComponentActivity() {

    private lateinit var web: WebView
    private lateinit var status: TextView
    private var loadedUrl: String? = null
    /**
     * The origin the webui is served from: `127.0.0.1:<daemon port>`.
     *
     * This is the boundary for everything the page can do. The JavaScript bridge
     * reaches the microphone, the file picker, the package installer and the
     * workspace — so it must only exist on the page the app itself loaded, and
     * only for as long as that page is the one on screen.
     *
     * The port is part of it on purpose. The daemon binds a random port, so
     * "127.0.0.1:anything" is not the same page: any other process on the device
     * can bind a loopback port and serve whatever it likes. A host-only check
     * would let a link the model emits navigate that page *inside the WebView*,
     * where the bridge would still be reachable.
     */
    private var trustedOrigin: String? = null
    private var bound = false
    /** Where the camera app writes the picture it was asked to take, if any. */
    private var pendingCaptureFile: File? = null
    /** The `content://` URI handed to the camera for that file (granted, then revoked). */
    private var pendingCaptureUri: Uri? = null
    /** Delayed capture cleanup; the page reads the URI asynchronously. */
    private val cleanupHandler = android.os.Handler(android.os.Looper.getMainLooper())
    /** 保持 binder 引用：自愈重启后 URL 会变，回到前台要能对出来。 */
    private var binder: AgentService.LocalBinder? = null
    /** 当前连着的「外部守护进程」（adb shell 里的 atomcode daemon），null 表示用本机的。 */
    private var external: ExternalDaemon.Endpoint? = null
    /** Whether all-files access was already granted when this screen opened. */
    private var storageGrantedAtStart = false
    private var askedForStorage = false
    /**
     * Files another app shared into this one, waiting for the page to collect them.
     *
     * A queue rather than a direct call: a share can launch the process, and the
     * WebView is not loaded yet at that point. `MainActivity.HostBridge.takeShares`
     * drains it.
     */
    private val pendingShares = java.util.concurrent.CopyOnWriteArrayList<String>()
    /** Text another app shared (`EXTRA_TEXT`), drained with the files. */
    @Volatile private var pendingShareText: String? = null
    /**
     * The in-app recorder used when the phone has no recogniser to borrow.
     *
     * Lazy: it wants the product tree, and constructing it during `onCreate`
     * would be the one moment the directory is guaranteed not to be asked for.
     * It also must not be created for a session that never records — holding a
     * microphone handle open is not something an idle app should do.
     *
     * The tree is the product dir (`filesDir/atomcode`), not `cacheDir`: the
     * daemon resolves the product dir from `ATOMCODE_HOME`, and it has to be
     * able to find a recording to transcribe it — and to refuse everything else.
     */
    private val voice by lazy { VoiceRecorder(File(filesDir, "atomcode")) }
    /**
     * What the system speech recogniser heard, waiting for the page to collect it.
     *
     * A field rather than a direct call for the same reason as [pendingShares]: the
     * result arrives on this activity's `onActivityResult`, and the page may have
     * been reloaded in between. `HostBridge.takeVoiceText` drains it.
     */
    @Volatile private var pendingVoiceText: String? = null
    /**
     * A conversation a notification tap asked for, waiting for the page to exist.
     *
     * Same shape as [pendingShares] and for the same reason: the tap can be what
     * launches the process, and there is no WebView to navigate yet. [load] folds it
     * into the URL it is about to open.
     */
    private var pendingOpenSession: String? = null
    /** The daemon URL without any `session` parameter — what a tap re-loads from. */
    private var agentUrl: String? = null

    /**
     * One-shot request to be excluded from Doze.
     *
     * Some OEM builds throw or have no such activity at all; both are fine, the
     * click-through is a bonus on top of the JNI-driven wake lock, never a
     * precondition for a turn to finish.
     */
    private fun requestBatteryExemptionOnce() {
        val prefs = getSharedPreferences("atomcode", MODE_PRIVATE)
        if (prefs.getBoolean("battery_exemption_asked", false)) return
        val power = getSystemService(PowerManager::class.java) ?: return
        if (power.isIgnoringBatteryOptimizations(packageName)) {
            prefs.edit().putBoolean("battery_exemption_asked", true).apply()
            return
        }
        prefs.edit().putBoolean("battery_exemption_asked", true).apply()
        try {
            startActivity(
                Intent(
                    Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                    Uri.parse("package:$packageName"),
                )
            )
        } catch (failure: Exception) {
            Log.i(TAG, "battery-optimisation exemption unavailable: ${failure.message}")
        }
    }

    /**
     * One-shot request for the exact-alarm permission.
     *
     * `SCHEDULE_EXACT_ALARM` is **not** pre-granted to apps targeting Android 13
     * and later, so a fresh install cannot use `setExactAndAllowWhileIdle` — it
     * falls back to `setAndAllowWhileIdle`, which the system may postpone for
     * hours under Doze. A scheduled task would then run very late (and several
     * missed periods are caught up in one go).
     *
     * Declining is a supported outcome: the alarm still fires, just not on
     * time.
     */
    private fun requestExactAlarmOnce() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        val alarms = getSystemService(android.app.AlarmManager::class.java) ?: return
        if (alarms.canScheduleExactAlarms()) return
        val prefs = getSharedPreferences("atomcode", MODE_PRIVATE)
        if (prefs.getBoolean("exact_alarm_asked", false)) return
        prefs.edit().putBoolean("exact_alarm_asked", true).apply()
        try {
            startActivity(
                Intent(
                    Settings.ACTION_REQUEST_SCHEDULE_EXACT_ALARM,
                    Uri.parse("package:$packageName"),
                )
            )
        } catch (failure: Exception) {
            Log.i(TAG, "exact-alarm permission unavailable: ${failure.message}")
        }
    }

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, service: IBinder?) {
            bound = true
            val local = service as? AgentService.LocalBinder ?: return
            binder = local
            val url = local.url()
            if (url != null) {
                load(url)
            } else {
                showError(local.lastError())
                // 上一次启动失败时，服务自己不会重试（它只在 url 为空时尝试一次）。
                // 绑定到服务是“再试一次”的自然时机。
                AgentService.start(this@MainActivity)
            }
        }

        override fun onServiceDisconnected(name: ComponentName?) {
            bound = false
            binder = null
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Android 13+ makes notifications a runtime permission. The foreground
        // service runs either way, but without the grant its status notification
        // is silently dropped — so the agent looks like it has no background
        // state at all. Ask once, on first launch.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) !=
            android.content.pm.PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), NOTIFICATION_REQUEST)
        }

        // Ask once for a battery-optimisation exemption: with it the system does
        // not Doze this app, so a turn survives a sleeping screen. Declining is a
        // supported outcome, not an error — the runtime notifies the service over
        // JNI on every turn boundary, so the wake lock still follows the work.
        requestBatteryExemptionOnce()

        // The same reasoning for the alarm itself: `SCHEDULE_EXACT_ALARM` is not
        // pre-granted on Android 13+, and an inexact alarm under Doze can be
        // postponed for hours — a scheduled task would run very late.
        requestExactAlarmOnce()

        // A build without the official request-signing overlay cannot pass the
        // AtomGit gateway: it answers every turn with `ATOMCODE_SIG_MISSING` (403).
        // The page shows a banner for this; log it too, because the first thing a
        // person does with a build that "just fails" is read logcat.
        if (!NativeAgent.nativeGatewaySigningAvailable()) {
            Log.w(TAG, "this build cannot sign AtomGit gateway requests (codingplan-crypto overlay absent)")
        }

        // Debug builds only: lets `adb forward` + chrome://inspect drive the page
        // for on-device UI verification. Release builds keep devtools off.
        if (applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE != 0) {
            WebView.setWebContentsDebuggingEnabled(true)
        }

        val root = FrameLayout(this)
        web = WebView(this).apply {
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.databaseEnabled = true
            // The webui is a local SPA; let it keep its own cookie and storage.
            settings.mediaPlaybackRequiresUserGesture = false
            // The webui opens its sign-in page with `window.open(url, '_blank')`
            // and treats a `null` return as "the browser blocked the pop-up".
            // A WebView cannot open a tab, so the page is handed to the system
            // browser instead — see `installExternalLinkBridge`.
            addJavascriptInterface(HostBridge(), BRIDGE_NAME)
            webViewClient = object : WebViewClient() {
                // Every in-app navigation stays on the daemon's origin. A link
                // the model emits, and the OAuth sign-in page, both leave it —
                // those go to the system browser, which is where a sign-in
                // belongs anyway (the page then polls the daemon, so no callback
                // into this app is needed).
                //
                // The comparison is on the whole origin, port included. A host
                // check alone would let `http://127.0.0.1:<other port>` — a page
                // any local process can serve — load inside this WebView, where
                // the bridge is still installed.
                override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                    if (isTrusted(request.url)) return false
                    openInBrowser(request.url.toString())
                    return true
                }

                override fun onPageStarted(view: WebView, url: String, favicon: android.graphics.Bitmap?) {
                    super.onPageStarted(view, url, favicon)
                    // The bridge is installed for the webui's origin only. If
                    // something else is being loaded here, it must not be able to
                    // reach the microphone, the file picker or the installer.
                    if (isTrusted(Uri.parse(url))) {
                        view.addJavascriptInterface(HostBridge(), BRIDGE_NAME)
                    } else {
                        view.removeJavascriptInterface(BRIDGE_NAME)
                    }
                }

                override fun onPageFinished(view: WebView, url: String) {
                    super.onPageFinished(view, url)
                    if (!isTrusted(Uri.parse(url))) return
                    installExternalLinkBridge(view)
                }
            }
            webChromeClient = object : WebChromeClient() {
                override fun onShowFileChooser(
                    view: WebView,
                    callback: android.webkit.ValueCallback<Array<Uri>>,
                    params: FileChooserParams,
                ): Boolean {
                    // Attachment upload from the composer. The system picker is
                    // the only way an app sandbox can hand a file to the page.
                    fileCallback = callback
                    return try {
                        startActivityForResult(chooserFor(params), FILE_CHOOSER_REQUEST)
                        true
                    } catch (e: Exception) {
                        Log.w(TAG, "no file chooser available", e)
                        fileCallback = null
                        releasePendingCapture()
                        false
                    }
                }

                override fun onConsoleMessage(message: android.webkit.ConsoleMessage): Boolean {
                    Log.d(TAG, "webui: ${message.message()} (${message.sourceId()}:${message.lineNumber()})")
                    return true
                }
            }
        }
        status = TextView(this).apply {
            text = getString(R.string.starting)
            textAlignment = TextView.TEXT_ALIGNMENT_CENTER
        }
        root.addView(web)
        root.addView(status)
        setContentView(root)

        // Android draws every app edge-to-edge since API 35, so the window
        // extends under the navigation bar (and the keyboard). The WebView
        // reports the TOP inset through `env(safe-area-inset-top)` — which the
        // webui reserves — but it reports the bottom as 0, so the composer
        // would sit under the navigation bar and the keyboard would cover it.
        //
        // Pad the WebView container for the bottom inset here, where the real
        // numbers are known, and keep the top to the page's own
        // `env(safe-area-inset-top)`. The keyboard is the taller of the two, so
        // the composer stays reachable while typing.
        ViewCompat.setOnApplyWindowInsetsListener(root) { view, insets ->
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
            )
            val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
            view.setPadding(bars.left, 0, bars.right, maxOf(bars.bottom, ime.bottom))
            insets
        }

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                // The webui is an SPA with its own in-page navigation; back goes
                // through its history first, and only then leaves the app.
                if (web.canGoBack()) web.goBack() else {
                    isEnabled = false
                    onBackPressedDispatcher.onBackPressed()
                }
            }
        })

        // Before the runtime mounts: the `fs-saf` row refuses to apply until a
        // backend is installed, and a grant from a previous run has to be
        // re-announced to this fresh process.
        //
        // Only when all-files access is missing, though. A granted folder is the
        // fallback a Play-distributable build needs, not a preference: with real
        // storage access the agent should work on real paths, which `bash`, `git`
        // and language servers all understand — `content://` documents support
        // none of that.
        SafTree.restore(this)
        storageGrantedAtStart = Environment.isExternalStorageManager()
        if (!storageGrantedAtStart && SafTree.isReady()) {
            Log.i(TAG, "no all-files access; using the granted folder ${SafTree.displayName}")
            NativeAgent.nativeInstallSaf()
        }
        AgentService.start(this)
        bindService(Intent(this, AgentService::class.java), connection, Context.BIND_AUTO_CREATE)
        maybeAttachExternal()
        // A share can be what launched us. The page drains the queue when it
        // mounts, so all that happens here is copying the bytes.
        if (savedInstanceState == null) {
            ingestShareIntent(intent)
            openSessionFrom(intent)
        }
    }

    /**
     * A share that arrives while the app is already open (`singleTask`).
     *
     * `onCreate` only sees the launch intent, so this is the other half: copy the
     * content, then tell the page. The page cannot discover a new share by itself,
     * and an injected event is the only channel that reaches it without a reload.
     */
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        ingestShareIntent(intent)
        nudgeWebForShares()
        openSessionFrom(intent)
    }

    /**
     * Land on the conversation a notification was about.
     *
     * The page already knows how to open a conversation named in `?session=` — that
     * is how a reload restores one — so a tap re-loads with that parameter rather
     * than inventing a second navigation channel into the WebView. Tapping the same
     * notification twice does not reload: [load] compares against what is showing.
     */
    private fun openSessionFrom(intent: Intent?) {
        val session = intent?.getStringExtra(EXTRA_OPEN_SESSION)?.takeIf { it.isNotEmpty() } ?: return
        // Handled once: a config change must not re-navigate out of wherever the
        // user has since gone.
        intent.removeExtra(EXTRA_OPEN_SESSION)
        val base = agentUrl
        if (base == null) {
            // Still waiting for the service to hand us a URL; the first `load` carries it.
            pendingOpenSession = session
            return
        }
        pendingOpenSession = session
        load(base)
    }

    /**
     * Take the files or text another app shared into this one.
     *
     * The intent carries `content://` URIs, which no `bash`, `git` or language
     * server can open — the same reason this app asks for all-files access. So the
     * bytes are copied into our own cache first and the page receives real paths,
     * which is exactly what the built-in file picker produces. Images take the
     * same route: a path the model can `read_file`, rather than a second upload
     * channel.
     */
    private fun ingestShareIntent(intent: Intent?) {
        if (intent == null) return
        val action = intent.action
        if (action != Intent.ACTION_SEND && action != Intent.ACTION_SEND_MULTIPLE) return
        intent.getStringExtra(Intent.EXTRA_TEXT)?.trim()?.takeIf { it.isNotEmpty() }?.let {
            synchronized(pendingShares) { pendingShareText = it }
        }
        val uris = when (action) {
            Intent.ACTION_SEND -> listOfNotNull(shareStream(intent))
            else -> shareStreams(intent)
        }
        if (uris.isEmpty()) return
        val dir = File(cacheDir, SHARES_DIR).apply { mkdirs() }
        pruneStaleShares(dir)
        for ((index, uri) in uris.withIndex()) {
            // Same-millisecond copies of same-named files would otherwise truncate
            // each other: they are copied back to back and one share can carry two
            // entries whose last path segment matches.
            val target = File(dir, "${System.currentTimeMillis()}-$index-${shareName(uri)}")
            try {
                val input = contentResolver.openInputStream(uri) ?: continue
                // The activity is exported and accepts a share from any app, so
                // the stream is untrusted input: without a cap, one share could
                // fill the device's storage. The limit is counted while copying,
                // not from the header — a provider may lie about the length.
                val copied = input.use { source ->
                    target.outputStream().use { sink ->
                        val buffer = ByteArray(64 * 1024)
                        var total = 0L
                        while (true) {
                            val read = source.read(buffer)
                            if (read <= 0) break
                            total += read
                            if (total > MAX_SHARE_BYTES) {
                                throw IOException("the shared file is over the $MAX_SHARE_BYTES byte limit")
                            }
                            sink.write(buffer, 0, read)
                        }
                        total
                    }
                }
                synchronized(pendingShares) { pendingShares.add(target.absolutePath) }
                Log.i(TAG, "accepted a shared file: ${target.name} ($copied bytes)")
            } catch (failure: Exception) {
                Log.w(TAG, "could not copy a shared file", failure)
                target.delete()
            }
        }
    }

    /** The single stream of an `ACTION_SEND`, or null when it carries none. */
    @Suppress("DEPRECATION")
    private fun shareStream(intent: Intent): Uri? = intent.getParcelableExtra(Intent.EXTRA_STREAM)

    /** The streams of an `ACTION_SEND_MULTIPLE`. */
    @Suppress("DEPRECATION")
    private fun shareStreams(intent: Intent): List<Uri> =
        intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM) ?: emptyList()

    /**
     * A display name that is safe to create inside the cache directory.
     *
     * The name comes from another app, so it must not be able to point outside the
     * directory (`..`, separators, a leading dot): only a conservative character
     * set survives, and a nameless URI falls back to something that still works.
     */
    private fun shareName(uri: Uri): String {
        val raw = try {
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
                ?.use { cursor -> if (cursor.moveToFirst()) cursor.getString(0) else null }
        } catch (failure: Exception) {
            Log.w(TAG, "could not read the shared file's name", failure)
            null
        } ?: uri.lastPathSegment
        return File(raw ?: "shared").name
            .replace(Regex("[^A-Za-z0-9._-]"), "_")
            .ifEmpty { "shared" }
    }

    /** Drop shares nobody collected, so a cache full of them cannot grow forever. */
    private fun pruneStaleShares(dir: File) {
        val cutoff = System.currentTimeMillis() - STALE_SHARE_MS
        dir.listFiles()?.forEach { file ->
            if (file.lastModified() < cutoff) file.delete()
        }
    }

    /**
     * Tell the page a share arrived. Harmless before it has loaded: the queue is
     * drained on mount, so nothing is lost by the event going nowhere.
     */
    private fun nudgeWebForShares() {
        runOnUiThread {
            if (!this::web.isInitialized || loadedUrl == null) return@runOnUiThread
            web.evaluateJavascript("window.dispatchEvent(new Event('atomcode:share'))", null)
        }
    }

    /**
     * Tell the page a transcript is waiting. Harmless before it loads: the field is
     * drained on mount (see `HostBridge.takeVoiceText`), so nothing is lost.
     */
    private fun nudgeWebForVoice() {
        runOnUiThread {
            if (!this::web.isInitialized || loadedUrl == null) return@runOnUiThread
            web.evaluateJavascript("window.dispatchEvent(new Event('atomcode:voice'))", null)
        }
    }

    /** Send the viewer intent, and say so when the phone has nothing that takes it. */
    private fun launchViewer(file: File, intent: Intent) {
        try {
            startActivity(intent)
        } catch (missing: android.content.ActivityNotFoundException) {
            // A `.rs`, `.toml` or `.patch` file on a phone with no editor installed
            // is the common case. Naming the file is more useful than a stack trace
            // in logcat, and this is a person-visible action.
            Log.i(TAG, "no app can open ${file.name}", missing)
            toast(getString(R.string.no_viewer, file.name))
        } catch (failure: Exception) {
            Log.w(TAG, "could not hand ${file.name} to a viewer", failure)
            toast(getString(R.string.no_viewer, file.name))
        }
    }

    /**
     * What to tell the viewer the bytes are.
     *
     * The resolver knows the extension mapping already; the explicit fallback
     * matters for names it does not (`SKILL.md`, `.patch`), where the catch-all
     * type at least offers every app instead of failing the intent.
     */
    private fun viewerMimeType(file: File, uri: Uri): String {
        val fromResolver = try {
            contentResolver.getType(uri)
        } catch (failure: Exception) {
            null
        }
        if (!fromResolver.isNullOrEmpty()) return fromResolver
        return android.webkit.MimeTypeMap.getSingleton()
            .getMimeTypeFromExtension(file.extension.lowercase()) ?: "*/*"
    }

    override fun onResume() {
        super.onResume()
        // The helper can arrive by several routes — our own install prompt, a
        // file manager, `adb install` — and none of them tells us reliably: the
        // installer's activity result is not delivered at all on some OEMs
        // (measured on ColorOS), and a one-shot flag gets consumed by an
        // `onResume` that fires before the package is actually registered. So
        // the state is *compared* instead of remembered.
        reconcileHelperLinks()
        val granted = Environment.isExternalStorageManager()
        if (granted && !storageGrantedAtStart) {
            // The agent's workspace just moved from the app sandbox to shared
            // storage. That root is chosen once, at server start, so the server
            // has to be restarted for the change to take effect — the session
            // log on disk is untouched.
            storageGrantedAtStart = true
            AgentService.stop(this)
            AgentService.start(this)
            recreate()
            return
        }
        if (!granted && !askedForStorage) {
            askedForStorage = true
            promptStorageAccess()
        }
        // 自愈重启会换端口：界面还连着旧端口时，所有请求都会失败（页面是缓存里的）。
        // 回到前台时对一下当前服务的 URL，变了就重载 —— `load` 自己会跳过相同值。
        // 外部守护进程不在我们这个进程里，没人替它看活：回前台确认一次，断了就回落。
        external?.let { endpoint ->
            if (!ExternalDaemon.isAlive(endpoint.port)) {
                useInProcess(getString(R.string.external_lost))
            }
        }
        // 服务可能已经不在了（系统回收、被省电策略收掉、或它自己停掉自己）：通知、
        // 唤醒锁与忙闲统计全都停了，页面却还开着。回到前台是重起的自然时机——
        // `start` 幂等，已经在跑时只是再走一次 onStartCommand，不会起第二个运行时。
        if (!bound) {
            AgentService.start(this)
            bindService(Intent(this, AgentService::class.java), connection, Context.BIND_AUTO_CREATE)
        }
        binder?.url()?.let { current -> load(current) }
    }

    /**
     * Offer the folder picker, once, with an explanation.
     *
     * There is no all-files permission to ask for any more (see the manifest):
     * the system picker is the only route to anything outside the sandbox. The
     * dialog says what that costs — a granted folder is file-level access, not a
     * place `bash` or `git` can work — so nobody grants it expecting more.
     */
    private fun promptStorageAccess() {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.storage_title))
            .setMessage(getString(R.string.storage_message))
            .setPositiveButton(getString(R.string.saf_choose_folder)) { _, _ -> requestSafTree() }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    /** Ask the system picker for one folder to work in. */
    private fun requestSafTree() {
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply {
            addFlags(
                Intent.FLAG_GRANT_READ_URI_PERMISSION or
                    Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
                    Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION,
            )
        }
        try {
            @Suppress("DEPRECATION")
            startActivityForResult(intent, SAF_TREE_REQUEST)
        } catch (failure: Exception) {
            Log.w(TAG, "no system folder picker on this device", failure)
            toast(getString(R.string.saf_grant_failed))
        }
    }

    /** What the page may ask the host to do. Loopback page only. */
    inner class HostBridge {
        @android.webkit.JavascriptInterface
        fun openExternal(url: String) {
            runOnUiThread { openInBrowser(url) }
        }

        /**
         * Which provider APKs (`com.atomcode.tools`, `com.atomcode.tools.zig`, …) are
         * installed right now, as a JSON array of package ids.
         *
         * The panel needs this per provider: the market publishes one row per APK, and
         * "installed" for `zig` is a different package than "installed" for `make`.
         * A daemon-side answer could not say it — the daemon sees `<data>/bin` links,
         * not packages — so the state comes from the host that has `PackageManager`.
         *
         * Synchronous on purpose: the bridge call is on the WebView thread and a
         * `PackageManager` lookup is cheap; an async answer would leave the panel
         * rendering a "checking…" state for something that is already known.
         */
        @android.webkit.JavascriptInterface
        fun installedProviders(): String {
            return AgentService.HELPER_PACKAGES.mapNotNull { name ->
                try {
                    packageManager.getApplicationInfo(name, 0)
                    name
                } catch (missing: android.content.pm.PackageManager.NameNotFoundException) {
                    null
                }
            }.joinToString(prefix = "[", postfix = "]", separator = ",") { "\"$it\"" }
        }

        /**
         * Ask the platform to uninstall one provider APK.
         *
         * The app cannot remove another package by itself — that is a system
         * action — so this opens the system uninstall dialog for that package id.
         * Only the `package:` URI is handed over; the id is never used as a
         * command.
         *
         * Returns whether the dialog was launched. The verdict arrives in the
         * installer's own UI, so the panel reads [installedProviders] again
         * instead of waiting for it.
         */
        @android.webkit.JavascriptInterface
        fun uninstallProvider(packageId: String): Boolean {
            val id = packageId.trim()
            if (id.isEmpty()) return false
            return try {
                startActivity(Intent(Intent.ACTION_DELETE, Uri.parse("package:$id")))
                true
            } catch (failure: Exception) {
                Log.w(TAG, "no package uninstaller available", failure)
                false
            }
        }

        /**
         * Start the bundled CLI as an external daemon and switch to it.
         *
         * Returns nothing: the daemon needs seconds to answer `/health`, and this
         * runs on the WebView's bridge thread — a boolean here would always be a
         * lie (the same trap `installHelper` had). The outcome arrives as the
         * usual switch, or as a toast carrying the reason it failed.
         *
         * No confirmation dialog on purpose: the person just asked for it.
         */
        @android.webkit.JavascriptInterface
        fun startExternalDaemon() {
            Thread {
                val failure = ExternalDaemonLauncher.start(this@MainActivity)
                if (failure != null) {
                    Log.w(TAG, "external daemon did not start: $failure")
                    runOnUiThread { toast(failure) }
                    return@Thread
                }
                val trusted = ExternalDaemon.searchDirs(File(filesDir, "atomcode"))
                val hint = ExternalDaemon.searchDirs(
                    File(Environment.getExternalStorageDirectory(), SHARED_DIR),
                )
                val found = ExternalDaemon.discover(trusted, hint)
                runOnUiThread {
                    val endpoint = found.endpoint
                    if (endpoint == null) {
                        toast(getString(R.string.external_start_unseen))
                    } else {
                        useExternal(endpoint)
                    }
                }
            }.start()
        }

        /** Stop the daemon this app started, and fall back to the in-app agent. */
        @android.webkit.JavascriptInterface
        fun stopExternalDaemon() {
            Thread {
                ExternalDaemonLauncher.stop()
                runOnUiThread { if (external != null) useInProcess(null) }
            }.start()
        }

        /**
         * Whether the session log is kept app-private right now.
         *
         * Synchronous on purpose: it is a single file existence check, so the
         * page can render the toggle state without a round trip.
         */
        /**
         * What another app shared into this one, then forgets it.
         *
         * Returns `{"paths":[…],"text":"…"}`. Draining on read is deliberate: the
         * page calls this both when it mounts (the app may have been launched BY
         * the share) and on the `atomcode:share` event (the app was already open),
         * and a share must be inserted once, not every time the page mounts.
         */
        @android.webkit.JavascriptInterface
        fun takeShares(): String {
            // The add happens on the main thread while this runs on the WebView's
            // bridge thread; draining without the shared monitor could drop one.
            val (paths, text) = synchronized(pendingShares) {
                val paths = pendingShares.toList()
                pendingShares.clear()
                val text = pendingShareText.orEmpty()
                pendingShareText = null
                paths to text
            }
            return JSONObject().put("paths", JSONArray(paths)).put("text", text).toString()
        }

        /**
         * What speech input can borrow on this phone, as JSON.
         *
         * One field today, `recognizer`: whether any app answers
         * `ACTION_RECOGNIZE_SPEECH`. It is a probe rather than a guess because the
         * answer is not derivable from the platform: a phone can carry a keyboard
         * with its own private speech engine (measured: OPLUS + Baidu IME) and
         * still expose no `RecognitionService`, which is exactly the case where
         * the mic button used to fail with no explanation.
         *
         * The other two sources — a locally installed transcription plugin, and a
         * model provider — live behind the daemon, so the page asks there and
         * combines the answers. This method deliberately reports only what the
         * host itself can see.
         */
        @android.webkit.JavascriptInterface
        fun voiceCapabilities(): String = JSONObject()
            .put("recognizer", recognizerIntent().resolveActivity(packageManager) != null)
            .toString()

        /**
         * Hand the microphone to the phone's own speech recogniser.
         *
         * `ACTION_RECOGNIZE_SPEECH` is an Intent, not a permission: the recogniser
         * app owns the microphone, so this app never holds `RECORD_AUDIO` and no
         * audio enters the agent process — only the transcript does, through
         * [takeVoiceText].
         *
         * Returns `false` when the phone has no recogniser, so the page can offer
         * the fallbacks instead of a button that does nothing.
         */
        @android.webkit.JavascriptInterface
        fun startVoiceInput(): Boolean {
            val intent = recognizerIntent()
            if (intent.resolveActivity(packageManager) == null) {
                Log.i(TAG, "no speech recogniser installed")
                return false
            }
            runOnUiThread {
                try {
                    startActivityForResult(intent, VOICE_REQUEST)
                } catch (missing: android.content.ActivityNotFoundException) {
                    // Resolved a moment ago and gone now (a recogniser being
                    // updated). Nothing to recover: the page just gets no text.
                    Log.i(TAG, "speech recogniser refused the request", missing)
                }
            }
            return true
        }

        /** The recogniser request. Free-form, one result: the page wants a sentence. */
        private fun recognizerIntent(): Intent =
            Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
                putExtra(
                    RecognizerIntent.EXTRA_LANGUAGE_MODEL,
                    RecognizerIntent.LANGUAGE_MODEL_FREE_FORM,
                )
                putExtra(RecognizerIntent.EXTRA_MAX_RESULTS, 1)
            }

        /**
         * Start recording a sentence for a transcription engine that is not the
         * phone's recogniser.
         *
         * Answers `{"ok":true}` or `{"ok":false,"reason":"permission"|"busy"|
         * "unavailable"|"failed"}`. A reason, not a false: "you have not allowed the
         * microphone yet" and "this device cannot record at all" need different
         * sentences, and only the host knows which one it is.
         *
         * Asking for the permission here rather than at launch matches the
         * notification prompt: the app has no use for the microphone until the
         * person presses the button.
         */
        @android.webkit.JavascriptInterface
        fun startVoiceRecording(): String {
            if (checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) !=
                android.content.pm.PackageManager.PERMISSION_GRANTED
            ) {
                runOnUiThread {
                    requestPermissions(
                        arrayOf(android.Manifest.permission.RECORD_AUDIO),
                        MICROPHONE_REQUEST,
                    )
                }
                return JSONObject().put("ok", false).put("reason", "permission").toString()
            }
            val refusal = voice.start()
            return if (refusal == null) {
                JSONObject().put("ok", true).toString()
            } else {
                JSONObject().put("ok", false).put("reason", refusal).toString()
            }
        }

        /**
         * Stop recording and hand back the finished WAV.
         *
         * Answers `{"path":"…"}`; an empty path means the take was too short to
         * contain anything, which is a normal way to change your mind rather than
         * an error.
         */
        @android.webkit.JavascriptInterface
        fun stopVoiceRecording(): String {
            val file = voice.stop()
            return JSONObject().put("path", file?.absolutePath.orEmpty()).toString()
        }

        /** Throw the current take away (the page cancelled the recording). */
        @android.webkit.JavascriptInterface
        fun discardVoiceRecording() {
            voice.discard()
        }

        /**
         * The transcript the recogniser produced, then forgets it.
         *
         * Draining on read mirrors [takeShares]: the page calls this when it mounts
         * and on the `atomcode:voice` event, and the sentence must be inserted once.
         */
        @android.webkit.JavascriptInterface
        fun takeVoiceText(): String {
            val text = pendingVoiceText.orEmpty()
            pendingVoiceText = null
            return text
        }

        /**
         * Open a file the agent produced, with whatever app the phone has for it.
         *
         * The daemon cannot do this, by design: a sandboxed app process has no
         * `xdg-open`, and handing a path to another app needs an Intent, which only
         * this shell can send. `/fs/open` therefore answers "open the path from the
         * app UI" — the artifact chip is that UI, and without this method the chip
         * could only ever show that refusal.
         *
         * The decision is synchronous so the page knows whether to fall back: a path
         * this app cannot vouch for (`FileProvider` raises) returns `false`, and the
         * daemon's message — which names the path — is the better answer then. The
         * launch itself is posted to the main thread, where a missing viewer is
         * reported as a toast instead of a crash.
         */
        @android.webkit.JavascriptInterface
        fun openPath(path: String): Boolean {
            val file = File(path)
            if (!file.isAbsolute || !file.isFile) {
                Log.w(TAG, "not an absolute file path: $path")
                return false
            }
            // The page names the path, so the range is checked here rather than
            // left to `FileProvider`: the page could otherwise hand any readable
            // file on the device to a third app with read access. The
            // `FileProvider` declaration is the second line of defence, not the
            // only one.
            if (!isVouchable(file)) {
                Log.w(TAG, "outside the paths this app vouches for: $path")
                return false
            }
            val uri = try {
                FileProvider.getUriForFile(this@MainActivity, "$packageName.files", file)
            } catch (refused: IllegalArgumentException) {
                Log.w(TAG, "outside the paths this app can vouch for: $path", refused)
                return false
            }
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, viewerMimeType(file, uri))
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                // The viewer is a different task; keeping this one out of the back
                // stack leaves the chat exactly where it was after the viewer closes.
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            runOnUiThread { launchViewer(file, intent) }
            return true
        }

        /**
         * Whether this build can sign requests for the AtomGit gateway.
         *
         * Synchronous on purpose: the answer is a property of the linked `.so`
         * (the signing overlay is either in the build or it is not), and the page
         * decides on its first render whether to show the banner — an async answer
         * would make that warning appear a frame late, or after the person has
         * already sent a turn and been refused.
         */
        @android.webkit.JavascriptInterface
        fun gatewaySigning(): Boolean = NativeAgent.nativeGatewaySigningAvailable()

        @android.webkit.JavascriptInterface
        fun sessionsPrivate(): Boolean = SessionsLocation.isPrivate(this@MainActivity)

        /**
         * Move the session log into (or out of) app-private storage.
         *
         * The new location only applies to the *next* process start — the host
         * pins the session root once, before the runtime exists — so this tells
         * the person to reopen the app rather than pretending it took effect.
         */
        @android.webkit.JavascriptInterface
        fun setSessionsPrivate(private: Boolean) {
            SessionsLocation.setPrivate(this@MainActivity, private)
            runOnUiThread {
                toast(getString(if (private) R.string.sessions_private_on else R.string.sessions_private_off))
            }
        }

        /**
         * Install the helper APK the daemon downloaded.
         *
         * The file lives in this app's own storage, and the system installer
         * cannot read a `file://` URI from another process — so it gets a
         * `content://` one from our own FileProvider, scoped to that one
         * directory.
         *
         * **Returns nothing on purpose.** This method runs on the WebView's
         * bridge thread, so `runOnUiThread` has not executed yet when it
         * returns — a boolean here would always be `false` and the page showed
         * "no installer available" even while the prompt was on screen. The
         * outcome is not knowable at this point anyway: the person installs in
         * the system UI, and the page learns the result by asking for the
         * helper status again.
         */
        @android.webkit.JavascriptInterface
        fun installHelper(path: String) {
            runOnUiThread { installHelperApk(path) }
        }
    }

    /**
     * Whether the optional helper APK is installed right now.
     *
     * Uses the package manager rather than the `<data>/bin` links: the links
     * are written by the host at start-up, so right after an install they are
     * exactly what is still missing. The package is the truth.
     */
    private fun helperInstalled(): Boolean = AgentService.HELPER_PACKAGES.any { name ->
        try {
            packageManager.getApplicationInfo(name, 0)
            true
        } catch (missing: android.content.pm.PackageManager.NameNotFoundException) {
            false
        }
    }

    /**
     * Make the helper's state and its `<data>/bin` links agree.
     *
     * The links are written by the host at start-up, so whenever the helper is
     * installed or removed while the app is alive they go stale. Restarting is
     * the only way to re-link, and it is safe: the session log is durable, so a
     * restart resumes rather than loses.
     *
     * `make` is the probe because every helper build ships it — unlike
     * `atomcode`, which only newer helpers carry, and comparing against a link
     * that may legitimately be missing would restart on every resume.
     */
    private fun reconcileHelperLinks() {
        val installed = helperInstalled()
        val linked = File(filesDir, "atomcode/bin/make").exists()
        if (installed == linked) return
        Log.i(
            TAG,
            "helper state changed (installed=$installed, linked=$linked); restarting the agent",
        )
        restartAgent()
        if (installed) toast(getString(R.string.helper_installed))
    }

    /**
     * Hand the helper APK to the system package installer.
     *
     * The APK must sit inside the directory our FileProvider publishes
     * (`files/atomcode/helper`); a path outside it cannot be shared, and the
     * installer would be handed a URI it cannot read.
     */
    private fun installHelperApk(path: String): Boolean {
        val file = File(path)
        if (!file.isFile) {
            Log.w(TAG, "helper APK is missing: $path")
            return false
        }
        // The provider root is broader than the helper directory (openPath shares
        // workspace/session files through it), so enforce the KDoc's contract here
        // instead of trusting the provider alone.
        val helperDir = File(filesDir, "atomcode/helper").canonicalFile
        val canonical = try {
            file.canonicalFile
        } catch (failure: Exception) {
            Log.w(TAG, "cannot resolve the helper APK path", failure)
            return false
        }
        if (!canonical.path.startsWith(helperDir.path + File.separator)) {
            Log.w(TAG, "helper APK outside the helper directory: $path")
            return false
        }
        val uri = try {
            androidx.core.content.FileProvider.getUriForFile(this, "$packageName.files", canonical)
        } catch (failure: Exception) {
            Log.w(TAG, "cannot share the helper APK", failure)
            return false
        }
        val intent = Intent(Intent.ACTION_INSTALL_PACKAGE).apply {
            setDataAndType(uri, "application/vnd.android.package-archive")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        return try {
            // No activity result is awaited: the installer's verdict is not
            // delivered on some OEMs, and `onResume` reconciles the state
            // anyway — which also covers installs that arrive by other routes.
            startActivity(intent)
            true
        } catch (failure: Exception) {
            Log.w(TAG, "no package installer available", failure)
            false
        }
    }

    /**
     * Make `window.open(external)` reach the system browser and report success.
     *
     * Returning an object (rather than `null`) matters: the webui reads a `null`
     * return as a blocked pop-up and shows "the browser blocked the sign-in
     * page". The object also gives it something to set `opener = null` on, which
     * is the part of `noopener` the page cares about.
     *
     * Idempotent — injected on every page load because the SPA may be reloaded.
     */
    private fun installExternalLinkBridge(view: WebView) {
        val script = """
            (function () {
              if (window.__atomcodeHostBridge) return;
              window.__atomcodeHostBridge = true;
              var original = window.open;
              window.open = function (url, target, features) {
                try {
                  if (url && /^https?:/i.test(String(url))) {
                    AtomCodeHost.openExternal(String(url));
                    return { opener: null, closed: false, focus: function () {}, close: function () {} };
                  }
                } catch (e) { /* fall through to the real open */ }
                return original ? original.call(window, url, target, features) : null;
              };
            })();
        """.trimIndent()
        view.evaluateJavascript(script, null)
    }

    /**
     * Whether `url` is the daemon's own page — the only one that may hold the
     * JavaScript bridge.
     *
     * The comparison is on scheme, host **and port**. The daemon binds a random
     * loopback port, so `http://127.0.0.1:<other port>` is a different page
     * served by a different process: any app on the device can bind one and
     * answer with whatever it likes. A host-only check would treat that page as
     * ours, and a link the model emits could navigate into it — inside the
     * WebView, where the bridge would still be installed.
     */
    private fun isTrusted(url: Uri): Boolean {
        val trusted = trustedOrigin ?: return false
        return url.scheme == "http" &&
            (url.host == "127.0.0.1" || url.host == "localhost") &&
            originOf(url) == trusted
    }

    /** `scheme://host:port`, the part that decides "same page". */
    private fun originOf(url: Uri): String {
        val host = url.host ?: return ""
        // The default port of `http` is 80; the daemon never uses it, but a URL
        // that spells it out is still the same origin as one that does not.
        val port = if (url.port == -1) 80 else url.port
        return "${url.scheme}://$host:$port"
    }

    /**
     * Whether this app vouches for handing `file` to another app.
     *
     * The page names the path, so the range is decided here: the product
     * directory (this app's own tree) and the shared workspace
     * (`/storage/emulated/0/AtomCode`) are the two directories the agent works
     * in. Anything else on the device — another app's directory, the DCIM
     * folder, a file a photo app left behind — is not this app's to hand out.
     *
     * The comparison is on the **canonical** path, so a path that walks out of
     * the tree with `..` and comes back is judged by where it lands, not by how
     * it was spelled.
     */
    private fun isVouchable(file: File): Boolean {
        val canonical = try {
            file.canonicalFile
        } catch (missing: IOException) {
            return false
        }
        val roots = listOf(
            File(filesDir, "atomcode").canonicalFile,
            File(Environment.getExternalStorageDirectory(), SHARED_DIR).canonicalFile,
        )
        val root = roots.firstOrNull { candidate ->
            canonical.path == candidate.path ||
                canonical.path.startsWith(candidate.path + File.separator)
        } ?: return false
        val relative = if (canonical.path == root.path) {
            ""
        } else {
            canonical.path.removePrefix(root.path).removePrefix(File.separator)
        }
        // The session log is the whole conversation, and it lives under
        // `.sessions` — private or shared, at any depth. The FileProvider roots
        // cannot express an exclusion, so the range is narrowed here (the old
        // check only covered the private spelling, leaving the shared one
        // vouchable).
        if (relative.split(File.separatorChar).any { it == ".sessions" }) {
            return false
        }
        // A file sitting directly at a root under a credential name is the same
        // story one directory up: `.git-credentials` is a token in plain text,
        // `config.toml`/`auth.toml` carry provider keys, `mcp.json` can carry
        // server credentials, and `daemon-<port>.json` is the token handoff. The
        // page names the path, so the range is decided here — not left to the
        // broader FileProvider declaration.
        if (relative.none { it == File.separatorChar } && isSensitiveRootFile(relative)) {
            return false
        }
        return true
    }

    /** Credential- or key-bearing names that may sit directly at a product root. */
    private fun isSensitiveRootFile(name: String): Boolean =
        name == ".git-credentials" || name == "config.toml" || name == "auth.toml" ||
            name == "mcp.json" || (name.startsWith("daemon-") && name.endsWith(".json"))

    /** Hand an external URL to whichever app handles it (browser, usually). */
    private fun openInBrowser(url: String) {        if (!url.startsWith("http://") && !url.startsWith("https://")) {
            Log.w(TAG, "refusing to open non-http URL: $url")
            return
        }
        try {
            startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            })
        } catch (e: Exception) {
            Log.e(TAG, "no app can open $url", e)
            status.visibility = android.view.View.VISIBLE
            status.text = getString(R.string.no_browser)
        }
    }

    /**
     * 尝试连上外部守护进程（`adb shell` 里跑的 `atomcode daemon`）。
     *
     * 发现只能间接做：Android 不允许应用枚举其它 uid 的进程，所以靠共享目录里的
     * 汇合文件 `daemon-<port>.json`（给出端口与 token）加 `/health` 指纹（证明它
     * 确实在跑、而且是我们的）。询问只做一轮：拒绝过的端口不再打扰，端口变了再问。
     */
    private fun maybeAttachExternal() {
        val shared = File(Environment.getExternalStorageDirectory(), SHARED_DIR)
        // 私有目录里的汇合文件可以给 token；共享存储里的只当端口线索（谁都能读）。
        val trusted = ExternalDaemon.searchDirs(File(filesDir, "atomcode"))
        val hint = ExternalDaemon.searchDirs(shared)
        Thread {
            val found = ExternalDaemon.discover(trusted, hint)
            runOnUiThread { handleDiscovery(found) }
        }.start()
    }

    /** 把发现结果翻译成一次询问：能直接连的，或只拿到“要 token”的端口。 */
    private fun handleDiscovery(found: ExternalDaemon.Discovery) {
        // `discover` runs on a bare thread; the posted callback can land after the
        // activity is gone, and showing a dialog then throws BadTokenException.
        if (isFinishing || isDestroyed) return
        val prefs = getSharedPreferences("atomcode", MODE_PRIVATE)
        val endpoint = found.endpoint
        if (endpoint != null) {
            if (endpoint.port == prefs.getInt("external_declined_port", 0)) return
            // The saved yes was given to an endpoint that carried a credential.
            // An endpoint that only answered "I am here" has not proven it is
            // the same daemon — ask again instead of inheriting the choice.
            if (endpoint.authenticated && endpoint.port == prefs.getInt("external_port", 0)) {
                // 上次就已经选过它：直接用，不再问第二遍。
                useExternal(endpoint)
            } else {
                askAboutExternal(endpoint)
            }
            return
        }
        val port = found.needsTokenPort ?: return
        if (port == prefs.getInt("external_token_declined_port", 0)) return
        askForToken(port)
    }

    /**
     * 共享存储里发现了 daemon，但它要 token 才肯干活。
     *
     * 凭据不从共享存储取（那里的文件谁都能读），所以只有两条路：用户手输，或以
     * `--no-auth` 重起。输过一次就不再为同一个端口打扰。
     */
    private fun askForToken(port: Int) {
        val input = android.widget.EditText(this).apply {
            hint = getString(R.string.external_token_hint)
            setSingleLine()
        }
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.external_token_title))
            .setMessage(getString(R.string.external_token_message, port))
            .setView(input)
            .setPositiveButton(getString(R.string.external_token_connect)) { _, _ ->
                val token = input.text.toString().trim()
                if (token.isEmpty()) return@setPositiveButton
                // The token is user input: `&`, `#`, `%` or a space would otherwise
                // change the query grammar and the daemon would see a truncated
                // credential while the page only shows "authentication failed".
                useExternal(
                    ExternalDaemon.Endpoint(port, "http://127.0.0.1:$port/?token=" + Uri.encode(token), true),
                )
            }
            .setNegativeButton(getString(R.string.external_local)) { _, _ ->
                getSharedPreferences("atomcode", MODE_PRIVATE).edit()
                    .putInt("external_token_declined_port", port)
                    .apply()
            }
            .show()
    }

    private fun askAboutExternal(endpoint: ExternalDaemon.Endpoint) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.external_title))
            .setMessage(getString(R.string.external_message, endpoint.port))
            .setPositiveButton(getString(R.string.external_switch)) { _, _ -> useExternal(endpoint) }
            .setNegativeButton(getString(R.string.external_local)) { _, _ ->
                getSharedPreferences("atomcode", MODE_PRIVATE).edit()
                    .putInt("external_declined_port", endpoint.port)
                    .apply()
            }
            .show()
    }

    private fun useExternal(endpoint: ExternalDaemon.Endpoint) {
        external = endpoint
        getSharedPreferences("atomcode", MODE_PRIVATE).edit()
            .putInt("external_port", endpoint.port)
            .remove("external_declined_port")
            .apply()
        // 前台服务留着（通知、唤醒锁、忙碌统计都还要它），但只陪跑外部 daemon；
        // 进程内 daemon 单独停掉：两份运行时同时写一份会话日志会互相打架。
        AgentService.attachExternal(this, endpoint.port)
        NativeAgent.nativeStop()
        if (bound) {
            unbindService(connection)
            bound = false
            binder = null
        }
        status.visibility = android.view.View.GONE
        load(endpoint.url, endpoint.authenticated)
        toast(getString(R.string.external_connected, endpoint.port))
    }

    /** 切回进程内守护进程。`reason` 非空时先说明为什么。 */
    private fun useInProcess(reason: String?) {
        external = null
        getSharedPreferences("atomcode", MODE_PRIVATE).edit().remove("external_port").apply()
        reason?.let { toast(it) }
        // 由服务自己清掉外部模式并重起进程内 daemon（URL 会换，绑定回调会重载）。
        AgentService.detachExternal(this)
        if (!bound) {
            bindService(Intent(this, AgentService::class.java), connection, Context.BIND_AUTO_CREATE)
        }
    }

    private fun toast(text: String) {
        android.widget.Toast.makeText(this, text, android.widget.Toast.LENGTH_LONG).show()
    }

    private fun load(url: String, withBridge: Boolean = true) {
        agentUrl = url
        // The origin the bridge is allowed to exist on. Taken from the daemon URL
        // the host handed us — not from whatever the page navigates to later.
        // An endpoint without a credential gets the page but not the bridge:
        // whatever answers that port has not proven it is ours, and the bridge
        // is the microphone, the vouched file range and the installer.
        trustedOrigin = if (withBridge) originOf(Uri.parse(url)) else null
        val session = pendingOpenSession
        pendingOpenSession = null
        val target = if (session != null) withSession(url, session) else url
        if (loadedUrl == target) return
        // 回前台与自愈重启都会重报同一个 daemon URL；页面此刻可能正显示这条 URL
        // 加上 `?session=`，直接按字符串比会判成"变了"，把刚跳过去的会话甩回落地页。
        // 没有新会话要开时，同一个 daemon 就不再重载。
        if (session == null && loadedUrl?.startsWith(url) == true) return
        loadedUrl = target
        status.visibility = android.view.View.GONE
        // The URL carries the auth token, so it is never logged. Whether a
        // conversation came with it is the part worth being able to see.
        Log.i(TAG, "page load: session=${session ?: "-"}")
        web.loadUrl(target)
    }

    /**
     * The daemon URL with `?session=<短 id>` appended.
     *
     * The page reads a short id and resolves it through `resolveSession`, which is
     * how a browser reload lands back in the same conversation; only the first 8
     * characters go in the URL, so the same shortening applies here.
     */
    private fun withSession(url: String, sessionId: String): String {
        val separator = if (url.contains('?')) '&' else '?'
        return url + separator + "session=" + Uri.encode(sessionId.take(8))
    }

    private fun showError(message: String?) {
        status.visibility = android.view.View.VISIBLE
        status.text = getString(R.string.start_failed, message ?: "unknown")
    }

    override fun onDestroy() {
        if (bound) {
            unbindService(connection)
            bound = false
        }
        // `fileCallback` is static and captures this activity's WebView; a picker
        // left open across a destroy would keep the whole screen alive. The
        // delayed capture cleanup holds the File too.
        fileCallback = null
        cleanupHandler.removeCallbacksAndMessages(null)
        web.destroy()
        super.onDestroy()
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == SAF_TREE_REQUEST) {
            val uri = data?.data
            if (resultCode != RESULT_OK || uri == null) {
                Log.i(TAG, "folder picker dismissed without a folder")
                return
            }
            if (!SafTree.attach(this, uri)) {
                toast(getString(R.string.saf_grant_failed))
                return
            }
            // The runtime is already up by now, so this announces a backend the
            // `fs-saf` row can use after the next mount; until then the current
            // world (all-files, in a build that has it) keeps working.
            NativeAgent.nativeInstallSaf()
            toast(getString(R.string.saf_granted, SafTree.displayName ?: uri.toString()))
            return
        }
        if (requestCode == VOICE_REQUEST) {
            val heard = if (resultCode == RESULT_OK) {
                data?.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)
                    ?.firstOrNull()
                    .orEmpty()
            } else {
                ""
            }
            if (heard.isBlank()) {
                // Dismissed, or nothing understood. Silence is the honest answer:
                // inserting an empty string would look like the mic did nothing.
                Log.i(TAG, "speech recogniser produced no text (result=$resultCode)")
                return
            }
            pendingVoiceText = heard
            nudgeWebForVoice()
            return
        }
        if (requestCode != FILE_CHOOSER_REQUEST) return
        val callback = fileCallback ?: return
        fileCallback = null
        val captured = pendingCaptureFile
        val capturedBytes = captured?.takeIf { it.exists() }?.length() ?: -1L
        val uris = when {
            resultCode != RESULT_OK -> null
            data?.clipData != null -> Array(data.clipData!!.itemCount) { data.clipData!!.getItemAt(it).uri }
            data?.data != null -> arrayOf(data.data!!)
            // 相机走 `EXTRA_OUTPUT`：结果里不带 URI，图直接写在预置的文件里。
            captured != null && capturedBytes > 0 ->
                arrayOf(FileProvider.getUriForFile(this, "$packageName.files", captured))
            // Some OEM cameras ignore `EXTRA_OUTPUT` and hand back a (downscaled) JPEG
            // in the intent extras instead — measured on OPPO's camera, whose save path
            // answers "open sharedFd failed: Permission denied" for a foreign provider.
            // That is still the picture the person took, so keep it.
            else -> saveCaptureFromExtras(data, captured)
        }
        Log.i(
            TAG,
            "file chooser result code=$resultCode uris=${uris?.size ?: 0} " +
                "captureBytes=$capturedBytes extras=${data?.hasExtra("data") == true}",
        )
        releasePendingCapture()
        callback.onReceiveValue(uris)
        // The WebView reads the URI ASYNCHRONOUSLY. Deleting the file here — which is
        // what this used to do — made every capture fail with ENOENT in
        // `cr_ContentUriUtils`, while the file itself looked fine on disk.
        if (captured != null && capturedBytes > 0) deleteCaptureLater(captured)
    }

    /** Give up our claim on the capture (grant and bookkeeping), not the bytes. */
    private fun releasePendingCapture() {
        val uri = pendingCaptureUri
        pendingCaptureUri = null
        pendingCaptureFile = null
        if (uri != null) {
            // The grant was given to a named camera package; it must not outlive the
            // hand-off.
            revokeUriPermission(
                uri,
                Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION,
            )
        }
    }

    /** Remove one scratch capture once the page has had time to read it. */
    private fun deleteCaptureLater(file: File) {
        cleanupHandler.postDelayed({ file.delete() }, CAPTURE_LINGER_MS)
    }

    /**
     * Delete captures from earlier sessions.
     *
     * A capture the page never read (the person backed out of the camera) would
     * otherwise stay in the cache forever; anything older than a few minutes is
     * certainly done with.
     */
    private fun pruneStaleCaptures(dir: File) {
        val cutoff = System.currentTimeMillis() - STALE_CAPTURE_MS
        dir.listFiles()?.forEach { file ->
            if (file.isFile && file.lastModified() < cutoff) file.delete()
        }
    }

    /**
     * Last resort for a camera that returns the picture in the result extras.
     *
     * Writes it over the scratch file we already advertised, so the page receives a
     * normal `content://` URI and everything downstream (compression, thumbnails) is
     * the same path as a picked image.
     */
    private fun saveCaptureFromExtras(data: Intent?, captured: File?): Array<Uri>? {
        val target = captured ?: return null
        val bitmap = try {
            @Suppress("DEPRECATION")
            data?.getParcelableExtra<android.graphics.Bitmap>("data")
        } catch (e: Exception) {
            Log.w(TAG, "camera extras are unreadable", e)
            null
        } ?: return null
        return try {
            java.io.FileOutputStream(target).use { stream ->
                bitmap.compress(android.graphics.Bitmap.CompressFormat.JPEG, 92, stream)
            }
            bitmap.recycle()
            arrayOf(FileProvider.getUriForFile(this, "$packageName.files", target))
        } catch (e: Exception) {
            Log.w(TAG, "could not keep the camera's extra picture", e)
            null
        }
    }

    /**
     * 「拍照」与「选文件」并列的文件选择框。
     *
     * `WebChromeClient.onShowFileChooser` 给的是系统文件选择器（相册/下载），它没有
     * 相机入口——想拍一张就得先退出应用。`ACTION_IMAGE_CAPTURE` 作为 chooser 的
     * initial intent 挂上去，两个入口就在同一屏里。相机只接受一个输出 URI，所以
     * 多选在拍照这条路上退化成一张（用户本来也只会拍一张）。
     */
    private fun chooserFor(params: WebChromeClient.FileChooserParams): Intent {
        val picker = params.createIntent()
        val capture = cameraCaptureIntent() ?: return picker
        val grant = Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
        val chooser = Intent.createChooser(picker, getString(R.string.attach_choose))
        chooser.putExtra(Intent.EXTRA_INITIAL_INTENTS, arrayOf(capture))
        // A chooser does not hand URI grants down to its EXTRA_INITIAL_INTENTS on
        // every OEM build: measured here, OPPO's camera logged `open sharedFd failed
        // with Permission denied` and the WebView then got ENOENT on the empty file.
        // So grant to the camera package by name and carry the flags on the chooser.
        chooser.addFlags(grant)
        val target = pendingCaptureUri
        if (target != null) {
            // Grant to EVERY app that can answer: a chooser does not hand URI grants
            // down to its EXTRA_INITIAL_INTENTS on every OEM build, and restricting to
            // MATCH_DEFAULT_ONLY already missed at least one camera here.
            val cameras = packageManager
                .queryIntentActivities(capture, 0)
                .mapNotNull { it.activityInfo?.packageName }
                .distinct()
            for (camera in cameras) {
                try {
                    grantUriPermission(camera, target, grant)
                } catch (e: Exception) {
                    Log.w(TAG, "could not grant the capture URI to $camera", e)
                }
            }
            Log.i(TAG, "camera capture granted to ${cameras.joinToString(",").ifEmpty { "no app" }}")
        }
        return chooser
    }

    /** `ACTION_IMAGE_CAPTURE`，输出落在 cache/captures/ 的 FileProvider URI 上。 */
    private fun cameraCaptureIntent(): Intent? {
        val dir = File(cacheDir, "captures").apply { mkdirs() }
        pruneStaleCaptures(dir)
        val target = File(dir, "capture-${System.currentTimeMillis()}.jpg")
        val uri = try {
            FileProvider.getUriForFile(this, "$packageName.files", target)
        } catch (e: Exception) {
            // 没有相机应用、或 provider 未配置：退回纯文件选择器，不拦住附件。
            Log.w(TAG, "camera capture is unavailable", e)
            return null
        }
        pendingCaptureFile = target
        pendingCaptureUri = uri
        return Intent(MediaStore.ACTION_IMAGE_CAPTURE).apply {
            putExtra(MediaStore.EXTRA_OUTPUT, uri)
            addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION or Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
    }

    /**
     * Restart the in-process agent.
     *
     * Used when the helper APK arrives: its binaries are linked at host
     * start-up, so the running server has to come back for `make`/`tcc`/`zig`
     * to be on `PATH`.
     */
    private fun restartAgent() {
        NativeAgent.nativeStop()
        // The service was started AND bound; stopping it alone leaves the binding
        // (and the old runtime) alive, so the restart would not take effect.
        if (bound) {
            unbindService(connection)
            bound = false
            binder = null
        }
        AgentService.stop(this)
        AgentService.start(this)
        bindService(Intent(this, AgentService::class.java), connection, Context.BIND_AUTO_CREATE)
    }

    companion object {
        private const val TAG = "AtomCode"
        /**
         * The name the page sees the host bridge under.
         *
         * Also the name the bridge is *removed* under when the WebView navigates
         * off the daemon's origin — the two must be the same string, so it lives
         * in one place.
         */
        private const val BRIDGE_NAME = "AtomCodeHost"
        /** 共享存储下 agent 的工作目录；外部 daemon 把 ATOMACODE_HOME 指到这里。 */
        private const val SHARED_DIR = "AtomCode"
        private const val FILE_CHOOSER_REQUEST = 0x51
        /** How long a camera capture stays readable after it is handed to the page. */
        private const val CAPTURE_LINGER_MS = 60_000L
        /** Captures untouched for this long are leftovers from a cancelled camera. */
        private const val STALE_CAPTURE_MS = 10 * 60_000L
        /** Where files shared in from other apps are copied before the page sees them. */
        private const val SHARES_DIR = "shares"
        /** Shared files nobody collected are cleaned up from the cache. */
        private const val STALE_SHARE_MS = 60 * 60_000L
        /**
         * The largest file a share may contribute.
         *
         * The activity is exported and takes a share from any app, so the bytes
         * are untrusted. 64 MB is comfortably above a photo or a log and far
         * below what would matter for filling a phone's storage.
         */
        private const val MAX_SHARE_BYTES = 64L * 1024 * 1024
        /** Runtime notification prompt (Android 13+). */
        private const val NOTIFICATION_REQUEST = 0x52
        /**
         * The system folder picker.
         *
         * A Play-distributable build cannot hold `MANAGE_EXTERNAL_STORAGE`, so a
         * folder has to be granted one at a time. The grant is persisted
         * (`takePersistableUriPermission`), which is what lets `SafTree.restore`
         * bring it back on the next start.
         */
        private const val SAF_TREE_REQUEST = 0x53
        /**
         * The system speech recogniser.
         *
         * `ACTION_RECOGNIZE_SPEECH` hands the microphone to whichever recogniser
         * app the phone has, so this app needs no `RECORD_AUDIO` permission and no
         * audio ever enters the agent process — only the text does.
         */
        private const val VOICE_REQUEST = 0x54
        /**
         * The microphone, asked for at the moment the fallback is used.
         *
         * The recogniser route never needs it — another app owns the microphone —
         * so this only appears when the phone has no recogniser and the person
         * picks "record and transcribe".
         */
        private const val MICROPHONE_REQUEST = 0x55
        /**
         * Set by a notification tap: which conversation to open.
         *
         * `AgentService` builds the intent, so the name lives here where both sides
         * can see it rather than being spelled out twice.
         */
        internal const val EXTRA_OPEN_SESSION = "com.atomcode.app.OPEN_SESSION"
        private var fileCallback: android.webkit.ValueCallback<Array<Uri>>? = null
    }
}