package pl.techkrzysiek.magicdab

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.drawable.Icon
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.browse.MediaBrowser
import android.media.session.PlaybackState
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.service.media.MediaBrowserService
import android.util.Base64
import android.util.Log
import org.json.JSONObject
import kotlin.concurrent.thread

/**
 * Keeps the receiver running: the server process, and the app's process
 * itself while the page plays with the screen off (a foreground service of
 * the media playback kind, its notification with the station and controls).
 * Without listening and out of sight it stops after a while (battery), unless
 * the tunnel serves others: then it runs on, the app closed too. The phone's
 * GPS for the server's position (PhoneLocation) is in here as well. It is
 * the media browser service too (Android Auto: CarBrowser): the car lists the
 * stations, and plays through the server's own sound output without the page.
 */
class RadioService : MediaBrowserService() {
    companion object {
        const val ACTION_TOGGLE = "pl.techkrzysiek.magicdab.TOGGLE"
        const val ACTION_QUIT = "pl.techkrzysiek.magicdab.QUIT"
        const val ACTION_SCAN = "pl.techkrzysiek.magicdab.SCAN"

        /** androidx.media.utils.MediaConstants.METADATA_KEY_IS_ADVERTISEMENT (1: present). */
        private const val METADATA_KEY_IS_ADVERTISEMENT = "android.media.metadata.ADVERTISEMENT"
        private const val CHANNEL = "playback"
        private const val NOTIFICATION = 1
        private const val IDLE_STOP_MS = 3 * 60_000L
        private const val SCAN_MS = 5 * 60_000L

        /** What the server wants of the app (/desktop/app) is asked this often. */
        private const val ASK_MS = 3000L

        /** The wake lock of the tunnel is renewed this often (it is taken for 12 h). */
        private const val RENEW_WAKE_MS = 3600_000L

        @Volatile
        var instance: RadioService? = null
            private set

        /** Asked for (it starts a moment later): the activity does not ask twice. */
        @Volatile
        var started = false
            private set

        /** From the activity on screen (a foreground service may not start from the background). */
        fun start(context: Context) {
            try {
                context.startForegroundService(Intent(context, RadioService::class.java))
                started = true
            } catch (e: Exception) {
                Log.e(MagicDab.TAG, "cannot start the service: $e")
            }
        }
    }

    private val main = Handler(Looper.getMainLooper())
    private lateinit var session: MediaSession
    private lateinit var server: ServerProcess

    /** The stick for the server (the app opens it, UsbBridge). */
    private lateinit var usb: UsbBridge

    /** The stick plugged in, the app on screen: Android may be asked again. */
    fun usbAgain() {
        if (::usb.isInitialized) usb.again()
    }
    private lateinit var audio: AudioManager
    /** Something plays: the page ([pagePlaying]) or the car through the server ([carPlaying]). */
    private var playing = false
    private var pagePlaying = false
    private var title = ""
    private var text = ""
    private var album = ""
    private var art: Bitmap? = null
    /** The station of the metadata Android Auto last announced (a new station: its "now
     *  playing" pops up; the same station with a new text, slide or SNR: quietly). */
    private var announced: String? = null
    /** The metadata last handed to the session (the same again is not sent). */
    private var lastMeta: List<Any?>? = null
    private var wake: PowerManager.WakeLock? = null
    private var wakeSince = 0L
    private var focus: AudioFocusRequest? = null

    /** Stopped for a call or another app's short sound: playing again after it. */
    private var resumeAfterFocus = false
    /** ... and it was the car that played (the server plays again, not the page). */
    private var resumeCar = false
    private var noisyRegistered = false

    /** The tunnel is on (/desktop/app): the receiver serves others, the app closed too. */
    @Volatile
    var serving = false
        private set

    /** The settings take the position from the phone's GPS (/desktop/app). */
    private var gpsWanted = false
    private lateinit var location: PhoneLocation

    /** The foreground service is of the location kind too (foreground). */
    private var withLocation = false

    @Volatile
    private var alive = true
    private var asking: Thread? = null

    /** The server answers; [status]: why it does not. */
    @Volatile
    var ready = false
        private set
    var status: String? = null
        private set

    /** Android Auto and the system's media browsers bind; nothing else does. */
    override fun onBind(intent: Intent?): IBinder? =
        if (intent?.action == SERVICE_INTERFACE) super.onBind(intent) else null

    private lateinit var car: CarBrowser

    /** Playing without the page (the car's controls): the server's own output, polled for what plays. */
    @Volatile
    private var carPlaying = false
    private var carSid: Long? = null
    /** The station the car asked for (its name until the server hears it). */
    private var carWanted: Long? = null

    /** When the car asked for a station (elapsedRealtime): the sound before it was another station's. */
    @Volatile
    private var carAskedAt = 0L
    private var carArtKey = ""

    /** A band scan by hand runs (/desktop/now "scan"): the car shows its progress, its button stops it. */
    @Volatile
    private var carScanning = false

    override fun onGetRoot(clientPackageName: String, clientUid: Int, rootHints: Bundle?): MediaBrowserService.BrowserRoot? {
        if (!car.allowed(clientPackageName, clientUid)) {
            Log.w(MagicDab.TAG, "media browser refused: $clientPackageName")
            return null
        }
        Log.i(MagicDab.TAG, "media browser: $clientPackageName")
        return car.root()
    }

    override fun onLoadChildren(parentId: String, result: MediaBrowserService.Result<MutableList<MediaBrowser.MediaItem>>) {
        result.detach()
        thread(name = "magicdab-car") {
            // (the server may still be starting: a few tries)
            var list = car.children(parentId)
            var tries = 0
            while (list.isEmpty() && parentId != CarBrowser.ROOT && tries++ < 10 && alive) {
                Thread.sleep(1000)
                list = car.children(parentId)
            }
            result.sendResult(list.toMutableList())
        }
    }

    /** Plays a station (or the one tuned: [channel] and [sid] null) through the server, the page or not. */
    private fun carPlay(channel: String?, sid: Long?) {
        // (from the car's controls: the foreground service may start now)
        foreground()
        if (!requestFocus()) return
        // (one sound: the page's own playing ends, the server plays the car's station)
        if (pagePlaying) MagicDab.pageAction("stop")
        carPlaying = true
        carWanted = sid
        carAskedAt = android.os.SystemClock.elapsedRealtime()
        playingChanged()
        thread(name = "magicdab-car-play") {
            val body = org.json.JSONObject().put("play", true)
            if (channel != null) body.put("channel", channel)
            if (sid != null) body.put("sid", sid)
            var answer: String? = null
            var tries = 0
            // (the server may still be starting)
            while (answer == null && tries++ < 20 && alive) {
                answer = MagicDab.local(this, "/desktop/play", body.toString())
                if (answer == null) Thread.sleep(500)
            }
            if (answer == null) main.post { setMedia(getString(R.string.app_name), getString(R.string.car_no_receiver), "", null) }
            main.post { pollNow() }
        }
    }

    /** Starts the band scan (the car's button or its entry in the lists) or stops it (POST /desktop/scan). */
    private fun carScan(start: Boolean) {
        foreground()
        carScanning = start
        updateSession()
        thread(name = "magicdab-car-scan") {
            MagicDab.local(this, "/desktop/scan", if (start) "{\"start\":true}" else "{\"start\":false}")
            main.post { pollNow() }
        }
    }

    private fun carStop() {
        if (!carPlaying) return
        carPlaying = false
        thread(name = "magicdab-car-stop") { MagicDab.local(this, "/desktop/play", "{\"play\":false}") }
        playingChanged()
    }

    /** What plays (GET /desktop/now) for the car's screen, every 2 s while the car plays or a scan runs. */
    private fun pollNow() {
        main.removeCallbacks(nowPoll)
        if (carPlaying || carScanning) main.post(nowPoll)
    }

    private val nowPoll: Runnable = object : Runnable {
        override fun run() {
            if (!(carPlaying || carScanning) || !alive) return
            thread(name = "magicdab-car-now") {
                val now = MagicDab.local(this@RadioService, "/desktop/now")?.let { runCatching { org.json.JSONObject(it) }.getOrNull() }
                if (now != null) {
                    val sid = if (now.isNull("sid")) null else now.optLong("sid")
                    // (null while the station is not heard yet: the name from the car's list;
                    // optString would give "null")
                    val station = (if (now.isNull("station")) null else now.optString("station").trim().ifEmpty { null })
                        ?: car.label(carWanted ?: sid) ?: getString(R.string.app_name)
                    val searching = now.optBoolean("searching")
                    // what the car's player says under the station: the search, the tuning, a
                    // weak signal, else the station's text; and the multiplex with its SNR
                    val channel = now.optString("channel").takeIf { it.isNotBlank() && it != "null" }.orEmpty()
                    // (sound from before the car asked for this station was another one's,
                    // or this one's long ago: the new one has not started yet, not a weak signal)
                    val asked = android.os.SystemClock.elapsedRealtime() - carAskedAt
                    val audioAge = (if (now.isNull("audioAgeMs")) null else now.optLong("audioAgeMs"))?.takeIf { it < asked }
                    val tunedFor = now.optLong("tunedForMs")
                    val text = when {
                        // (no tuner plugged in, or it fails)
                        !now.optBoolean("device", true) -> getString(R.string.car_no_tuner)
                        // (the follower tries another multiplex: which one, as it goes)
                        searching && channel.isNotEmpty() -> getString(R.string.car_searching_on, channel)
                        searching -> getString(R.string.car_searching)
                        audioAge == null && tunedFor < 10_000 -> getString(R.string.car_tuning, channel)
                        audioAge == null && asked < 10_000 -> getString(R.string.car_starting)
                        !now.optBoolean("synced") -> getString(R.string.car_no_sync, channel)
                        audioAge == null || audioAge > 1500 -> getString(R.string.car_weak)
                        now.isNull("dls") -> ""
                        else -> now.optString("dls")
                    }
                    val mux = listOf(now.optString("ensemble"), channel).filter { it.isNotBlank() && it != "null" }.joinToString(" ")
                    val album = if (now.optBoolean("synced") && mux.isNotEmpty()) getString(R.string.car_signal, mux, now.optDouble("snr", 0.0).toInt()) else mux
                    // the slide when there is one, else the logo; fetched again when it changes
                    // a band scan by hand: its progress instead of the station
                    val scan = now.optJSONObject("scan")
                    val artKey = "$sid/${now.optBoolean("slide")}/${now.optLong("slideAt")}"
                    val art = if (artKey != carArtKey && sid != null) {
                        (if (now.optBoolean("slide")) car.picture("/desktop/slide/$sid") else null) ?: car.picture("/desktop/logo/$sid")
                    } else {
                        null
                    }
                    main.post {
                        carSid = sid
                        if (artKey != carArtKey) {
                            carArtKey = artKey
                            this@RadioService.art = art
                        }
                        // (the scan over: the car's lists have what it found)
                        if (carScanning && scan == null) CarBrowser.LISTS.forEach { notifyChildrenChanged(it) }
                        carScanning = scan != null
                        if (scan != null) {
                            this@RadioService.title = getString(R.string.car_scanning)
                            this@RadioService.text = getString(
                                R.string.car_scan_progress,
                                scan.optString("channel"),
                                scan.optInt("index"),
                                scan.optInt("total"),
                                scan.optInt("found"),
                            )
                            this@RadioService.album = ""
                        } else {
                            this@RadioService.title = station
                            this@RadioService.text = text
                            this@RadioService.album = album
                        }
                        updateSession()
                        refresh()
                    }
                }
                main.postDelayed(this, 2000)
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        instance = this
        audio = getSystemService(AudioManager::class.java)
        title = getString(R.string.app_name)
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.channel_playback), NotificationManager.IMPORTANCE_LOW),
        )
        car = CarBrowser(this)
        session = MediaSession(this, "MagicDAB").apply {
            setCallback(object : MediaSession.Callback() {
                // the page plays when it is there; without it (the car) the server does
                override fun onPlay() = if (MagicDab.page?.get() != null) MagicDab.pageAction("play") else carPlay(null, null)
                override fun onPause() = stopAll()
                override fun onStop() = stopAll()
                override fun onSkipToNext() = skip(1)
                override fun onSkipToPrevious() = skip(-1)
                override fun onPlayFromMediaId(mediaId: String, extras: Bundle?) {
                    if (mediaId == CarBrowser.SCAN) carScan(true) else CarBrowser.parse(mediaId)?.let { (ch, sid) -> carPlay(ch, sid) }
                }
                override fun onPlayFromSearch(query: String?, extras: Bundle?) {
                    thread(name = "magicdab-car-search") {
                        val s = car.search(query.orEmpty())
                        main.post { if (s != null) carPlay(s.channel, s.sid) else carPlay(null, null) }
                    }
                }
                override fun onCustomAction(action: String, extras: Bundle?) {
                    when (action) {
                        ACTION_QUIT -> quit()
                        ACTION_SCAN -> carScan(!carScanning)
                    }
                }
            })
            setSessionActivity(openApp())
            isActive = true
        }
        sessionToken = session.sessionToken
        updateSession()
        foreground()
        usb = UsbBridge(this).also { it.start() }
        server = ServerProcess(this, usb.name) { r, s -> main.post { onServer(r, s) } }
        server.start()
        location = PhoneLocation(this)
        asking = thread(name = "magicdab-app") { askServer() }
        idleCheck()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // (every startForegroundService wants its startForeground)
        foreground()
        when (intent?.action) {
            ACTION_TOGGLE -> if (playing) stopAll() else if (MagicDab.page?.get() != null) MagicDab.pageAction("play") else carPlay(null, null)
            ACTION_QUIT -> quit()
        }
        return START_NOT_STICKY
    }

    /**
     * Swiped away from the recent apps: the page and its sound are gone, the
     * receiver goes too (it serves others through the tunnel: it runs on).
     */
    override fun onTaskRemoved(rootIntent: Intent?) {
        if (!serving) quit()
    }

    override fun onDestroy() {
        instance = null
        started = false
        alive = false
        asking?.interrupt()
        carPlaying = false
        main.removeCallbacksAndMessages(null)
        location.close()
        server.stop()
        usb.stop()
        releaseWake()
        unregisterNoisy()
        focus?.let { audio.abandonAudioFocusRequest(it) }
        session.release()
        ready = false
        MagicDab.serverChanged()
        super.onDestroy()
    }

    /** Stop from the notification, the car or a headset: the page's sound and the server's own. */
    private fun stopAll() {
        MagicDab.pageAction("stop")
        carStop()
    }

    /** Next / previous: the page's stations when it is there, else the car's A to Z list. */
    private fun skip(step: Int) {
        if (MagicDab.page?.get() != null && !carPlaying) {
            MagicDab.pageAction(if (step > 0) "next" else "previous")
            return
        }
        thread(name = "magicdab-car-skip") {
            val s = car.next(carSid, step)
            if (s != null) main.post { carPlay(s.channel, s.sid) }
        }
    }

    /** Everything ends: the server, this service and (unless [keepApp]) the activity. */
    fun quit(keepApp: Boolean = false) {
        if (!keepApp) MagicDab.page?.get()?.finishAndRemoveTask()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    /** From the page: it plays or stopped. */
    fun setPlaying(on: Boolean) {
        pagePlaying = on
        // (the page started while the car played, on the phone: its station plays, not both)
        if (on && carPlaying) carStop() else playingChanged()
    }

    private fun playingChanged() {
        val on = pagePlaying || carPlaying
        if (on == playing) {
            updateSession()
            refresh()
            return
        }
        playing = on
        if (on) {
            resumeAfterFocus = false
            if (!requestFocus()) {
                // (a call: the radio waits)
                MagicDab.pageAction("stop")
            }
            registerNoisy()
        } else {
            if (!resumeAfterFocus) focus?.let { audio.abandonAudioFocusRequest(it) }
            unregisterNoisy()
        }
        updateWake()
        updateSession()
        refresh()
        idleCheck()
    }

    /** From the page: the station, its text, the multiplex and the logo (a data: address). */
    fun setMedia(title: String, text: String, album: String, art: String?) {
        // (while the car plays, what the server says plays is shown: nowPoll)
        if (carPlaying) return
        this.title = title.ifBlank { getString(R.string.app_name) }
        this.text = text
        this.album = album
        this.art = art?.let { decode(it) }
        updateSession()
        refresh()
    }

    /** The receiver stops when no one listens, the app is out of sight and the tunnel is off. */
    fun idleCheck() {
        main.removeCallbacks(idleStop)
        if (!playing && !MagicDab.visible && !serving) main.postDelayed(idleStop, IDLE_STOP_MS)
    }

    /**
     * A band scan runs (the first one of a new installation, say, with the
     * phone put away): not stopped for want of a listener until it is over, at
     * most SCAN_MS (a page out of sight may not say that it ended).
     */
    private var scanUntil = 0L

    fun setScanning(on: Boolean) {
        scanUntil = if (on) android.os.SystemClock.elapsedRealtime() + SCAN_MS else 0L
        idleCheck()
    }

    private val idleStop: Runnable = Runnable {
        val wait = scanUntil - android.os.SystemClock.elapsedRealtime()
        if (wait > 0) {
            main.postDelayed(idleStop, wait)
            return@Runnable
        }
        if (!playing && !MagicDab.visible && !serving) {
            Log.i(MagicDab.TAG, "nobody listening: the receiver stops")
            quit(keepApp = true)
        }
    }

    fun serverTail(): String = server.tail()

    // ---------------------------------------------------------------- what the server wants: the tunnel, the GPS

    /** /desktop/app of the server while it answers (crates/server/src/main.rs). */
    private fun askServer() {
        while (alive) {
            if (ready) {
                MagicDab.local(this, "/desktop/app")?.let { runCatching { JSONObject(it) }.getOrNull() }?.let { w ->
                    main.post { if (alive) wants(w.optBoolean("serve"), w.optBoolean("gps")) }
                }
            }
            try {
                Thread.sleep(ASK_MS)
            } catch (e: InterruptedException) {
                return
            }
        }
    }

    private fun wants(serve: Boolean, gps: Boolean) {
        if (serve != serving) {
            serving = serve
            Log.i(MagicDab.TAG, if (serve) "the tunnel is on: the receiver runs on for others" else "the tunnel is off")
            refresh()
            idleCheck()
        }
        // (also renewed: the tunnel runs for days)
        updateWake()
        if (gps != gpsWanted) {
            gpsWanted = gps
            locationChanged()
        }
    }

    /** The GPS wanted or not, the permission given or not, the app back on screen. */
    fun locationChanged() {
        if (gpsWanted) {
            if (!withLocation) foreground()
            location.start()
        } else {
            location.stop()
            if (withLocation) foreground()
        }
    }

    private fun onServer(ready: Boolean, status: String?) {
        this.ready = ready
        this.status = status
        MagicDab.serverChanged()
    }

    // ---------------------------------------------------------------- notification

    private fun foreground() {
        if (Build.VERSION.SDK_INT < 29) {
            tryForeground { startForeground(NOTIFICATION, notification()) }
            return
        }
        val media = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
        // the GPS with the app out of sight: a location service (Android 14+: only
        // started with the app on screen; else the media kind alone)
        withLocation = gpsWanted && PhoneLocation.allowed(this) &&
            tryForeground { startForeground(NOTIFICATION, notification(), media or ServiceInfo.FOREGROUND_SERVICE_TYPE_LOCATION) }
        if (!withLocation) tryForeground { startForeground(NOTIFICATION, notification(), media) }
    }

    private fun tryForeground(start: () -> Unit): Boolean = try {
        start()
        true
    } catch (e: Exception) {
        // (Android 12+: not from the background; it runs in the foreground already then)
        Log.w(MagicDab.TAG, "foreground: $e")
        false
    }

    private fun refresh() {
        getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification())
    }

    private fun notification(): Notification {
        val toggle = action(if (playing) R.drawable.ic_stop else R.drawable.ic_play, if (playing) R.string.stop else R.string.play, ACTION_TOGGLE)
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat_magicdab)
            .setContentTitle(title)
            // what plays, else the multiplex (the receiver's state only before a station)
            .setContentText(text.ifEmpty { album.ifEmpty { getString(if (serving) R.string.serving else R.string.running) } })
            .setSubText(if (text.isEmpty()) null else album.ifEmpty { null })
            .setLargeIcon(art)
            .setContentIntent(openApp())
            .setOngoing(true)
            .setShowWhen(false)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .setCategory(Notification.CATEGORY_TRANSPORT)
            .addAction(toggle)
            .addAction(action(R.drawable.ic_quit, R.string.quit, ACTION_QUIT))
            .setStyle(Notification.MediaStyle().setMediaSession(session.sessionToken).setShowActionsInCompactView(0, 1))
            .build()
    }

    private fun action(icon: Int, label: Int, what: String): Notification.Action {
        val intent = Intent(this, RadioService::class.java).setAction(what)
        val pending = PendingIntent.getService(this, what.hashCode(), intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        return Notification.Action.Builder(Icon.createWithResource(this, icon), getString(label), pending).build()
    }

    private fun openApp(): PendingIntent =
        PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)

    /** The lock screen, Bluetooth, the media controls of Android 13+. */
    private fun updateSession() {
        val actions = PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_PLAY_PAUSE or
            PlaybackState.ACTION_STOP or PlaybackState.ACTION_SKIP_TO_NEXT or PlaybackState.ACTION_SKIP_TO_PREVIOUS
        session.setPlaybackState(
            PlaybackState.Builder()
                .setActions(actions)
                .setState(if (playing) PlaybackState.STATE_PLAYING else PlaybackState.STATE_PAUSED, PlaybackState.PLAYBACK_POSITION_UNKNOWN, 1f)
                // (the band scan: started from the car, stopped the same way)
                .addCustomAction(
                    PlaybackState.CustomAction.Builder(ACTION_SCAN, getString(if (carScanning) R.string.car_scan_stop else R.string.car_scan), R.drawable.ic_scan)
                        .build(),
                )
                .addCustomAction(PlaybackState.CustomAction.Builder(ACTION_QUIT, getString(R.string.quit), R.drawable.ic_quit).build())
                .build(),
        )
        // (live radio: no duration, no progress bar; Android Auto writes the artist
        // and the album with a comma between, so an empty text made ", 11B": the
        // album goes in the artist's place then, alone)
        val subtitle = text.ifEmpty { album }
        // (a band scan has its own "station": the car announces it once)
        val station = if (carScanning) "scan" else carSid?.let { "dab:$it" } ?: title
        val key = listOf(station, title, subtitle, album, art)
        if (key == lastMeta) return
        lastMeta = key
        val meta = MediaMetadata.Builder()
            .putString(MediaMetadata.METADATA_KEY_MEDIA_ID, station)
            .putString(MediaMetadata.METADATA_KEY_TITLE, title)
            .putString(MediaMetadata.METADATA_KEY_ARTIST, subtitle)
            .putString(MediaMetadata.METADATA_KEY_ALBUM, if (text.isEmpty()) null else album.ifEmpty { null })
            .putString(MediaMetadata.METADATA_KEY_DISPLAY_TITLE, title)
            .putString(MediaMetadata.METADATA_KEY_DISPLAY_SUBTITLE, subtitle)
        // the slide or logo: the background of the lock screen's player
        art?.let {
            meta.putBitmap(MediaMetadata.METADATA_KEY_ART, it)
            meta.putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, it)
        }
        // Android Auto pops up "now playing" at every change of the metadata: the DLS
        // (every few seconds on some stations), a slide, the SNR. Only a new station is
        // announced; the rest goes with the advertisement attribute, which Android Auto
        // documents as the way to update without the notification
        // (androidx MediaConstants.METADATA_KEY_IS_ADVERTISEMENT).
        if (station == announced) {
            meta.putLong(METADATA_KEY_IS_ADVERTISEMENT, 1)
        } else {
            announced = station
        }
        session.setMetadata(meta.build())
    }

    private fun decode(dataUrl: String): Bitmap? = try {
        val bytes = Base64.decode(dataUrl.substringAfter(','), Base64.DEFAULT)
        // (SVG logos are not read: the notification shows the app's icon then)
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.let { b ->
            // at most 640 px a side: the metadata goes through a binder, which
            // refuses a megabyte picture
            val scale = 640f / maxOf(b.width, b.height)
            if (scale >= 1f) b else Bitmap.createScaledBitmap(b, (b.width * scale).toInt().coerceAtLeast(1), (b.height * scale).toInt().coerceAtLeast(1), true)
        }
    } catch (e: Exception) {
        null
    }

    // ---------------------------------------------------------------- audio focus, staying awake

    private val focusChange = AudioManager.OnAudioFocusChangeListener { change -> onFocus(change) }

    private fun onFocus(change: Int) {
        when (change) {
            // (another player took over, in the car too: the server's sound ends as well)
            AudioManager.AUDIOFOCUS_LOSS -> {
                resumeAfterFocus = false
                stopAll()
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                if (playing) {
                    resumeAfterFocus = true
                    resumeCar = carPlaying
                    stopAll()
                }
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                if (resumeAfterFocus) {
                    resumeAfterFocus = false
                    if (resumeCar) carPlay(null, null) else MagicDab.pageAction("play")
                }
            }
            // (ducking for a short sound is done by Android itself)
        }
    }

    private fun requestFocus(): Boolean {
        val request = focus ?: AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build(),
            )
            .setOnAudioFocusChangeListener(focusChange, main)
            .build()
            .also { focus = it }
        return audio.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
    }

    /** Playing or serving others: the processor stays on with the screen off. */
    private fun updateWake() {
        if (playing || serving) acquireWake() else releaseWake()
    }

    /** The demodulator and the decoders need the processor with the screen off. */
    private fun acquireWake() {
        val w = wake ?: getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "MagicDAB:radio")
            .also {
                it.setReferenceCounted(false)
                wake = it
            }
        // (renewed with every start of playback, and every hour while serving)
        val now = android.os.SystemClock.elapsedRealtime()
        if (w.isHeld && now - wakeSince < RENEW_WAKE_MS) return
        wakeSince = now
        w.acquire(12 * 3600_000L)
    }

    private fun releaseWake() {
        val w = wake
        if (w != null && w.isHeld) w.release()
    }

    /** Headphones pulled out: silence, not the loudspeaker. */
    private val noisy = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (playing) stopAll()
        }
    }

    private fun registerNoisy() {
        if (noisyRegistered) return
        noisyRegistered = true
        val filter = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
        if (Build.VERSION.SDK_INT >= 33) registerReceiver(noisy, filter, Context.RECEIVER_NOT_EXPORTED) else registerReceiver(noisy, filter)
    }

    private fun unregisterNoisy() {
        if (!noisyRegistered) return
        noisyRegistered = false
        unregisterReceiver(noisy)
    }
}
