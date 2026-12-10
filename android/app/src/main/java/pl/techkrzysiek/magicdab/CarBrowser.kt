package pl.techkrzysiek.magicdab

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.media.MediaDescription
import android.media.browse.MediaBrowser
import android.os.Bundle
import android.os.Process
import android.service.media.MediaBrowserService
import android.util.Log
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL
import java.util.Locale

/**
 * Android Auto (and the system's media browsers): the stations as a tree the
 * car's screen shows, and playing without the page. The server plays through
 * its own sound output (POST /desktop/play, crates/server/src/main.rs); what
 * plays comes from GET /desktop/now. RadioService is the media browser
 * service, this is its part that knows the stations.
 *
 * The tree: Stations (A to Z, one entry per station, the multiplex where it
 * was received best), Multiplexes (each with its stations, and first the
 * band scan). An entry's id is "dab:<channel>:<SId in hex>"; the scan's is
 * [SCAN].
 */
class CarBrowser(private val context: Context) {
    companion object {
        const val ROOT = "root"
        private const val FAVORITES = "favorites"
        private const val STATIONS = "stations"
        private const val MUXES = "muxes"
        private const val MUX = "mux:"

        /** The entry that starts a band scan (RadioService: onPlayFromMediaId). */
        const val SCAN = "scan"

        /** The lists a scan changes (RadioService: notifyChildrenChanged after it). */
        val LISTS = listOf(FAVORITES, STATIONS, MUXES)

        /** Who may browse: Android Auto, the assistant, the system's media controls, the app. */
        private val ALLOWED = setOf(
            "com.google.android.projection.gearhead",
            "com.google.android.carassistant",
            "com.google.android.googlequicksearchbox",
            "com.android.systemui",
            "com.google.android.autosimulator",
        )

        // Android Auto's content style (androidx.media.utils.MediaConstants, as plain keys)
        private const val STYLE_SUPPORTED = "android.media.browse.CONTENT_STYLE_SUPPORTED"
        private const val STYLE_BROWSABLE = "android.media.browse.CONTENT_STYLE_BROWSABLE_HINT"
        private const val STYLE_PLAYABLE = "android.media.browse.CONTENT_STYLE_PLAYABLE_HINT"
        private const val STYLE_LIST = 1
        private const val STYLE_GRID = 2

        /** The page's favourites (MainActivity, "favorites"): SIds in the page's order. */
        fun saveFavorites(context: Context, sids: List<Long>) {
            MagicDab.prefs(context).edit().putString("favorites", sids.joinToString(",")).apply()
        }

        fun favorites(context: Context): List<Long> =
            MagicDab.prefs(context).getString("favorites", "").orEmpty().split(',').mapNotNull { it.trim().toLongOrNull() }

        fun id(channel: String, sid: Long) = "dab:$channel:${sid.toString(16).uppercase(Locale.ROOT)}"

        /** (channel, SId) of an entry's id. */
        fun parse(id: String): Pair<String, Long>? {
            val p = id.split(':')
            if (p.size != 3 || p[0] != "dab") return null
            return p[2].toLongOrNull(16)?.let { p[1] to it }
        }
    }

    /** A station as the car shows it. */
    /** [logo]: the server's logo of the station now (its file), part of the picture's address. */
    data class Station(val channel: String, val sid: Long, val label: String, val ensemble: String, val snr: Double, val logo: String? = null)

    @Volatile
    private var stations: List<Station> = emptyList()

    @Volatile
    private var byMux: Map<String, Pair<String, List<Station>>> = emptyMap()

    /** The server answered with its list once: an empty list is really empty then. */
    @Volatile
    private var loaded = false

    fun allowed(packageName: String, uid: Int): Boolean =
        uid == Process.myUid() || uid == Process.SYSTEM_UID || packageName in ALLOWED

    fun root(): MediaBrowserService.BrowserRoot {
        val extras = Bundle().apply {
            putBoolean(STYLE_SUPPORTED, true)
            putInt(STYLE_BROWSABLE, STYLE_LIST)
            putInt(STYLE_PLAYABLE, STYLE_LIST)
        }
        return MediaBrowserService.BrowserRoot(ROOT, extras)
    }

    /** The children of a node (from the server: not on the main thread). */
    fun children(parent: String): List<MediaBrowser.MediaItem> {
        if (parent == ROOT) {
            val root = mutableListOf<MediaBrowser.MediaItem>()
            if (favorites(context).isNotEmpty()) root += folder(FAVORITES, context.getString(R.string.car_favorites))
            root += folder(STATIONS, context.getString(R.string.car_stations))
            root += folder(MUXES, context.getString(R.string.car_muxes))
            return root
        }
        refresh()
        return when {
            parent == FAVORITES -> favorites(context).mapNotNull { sid -> stations.firstOrNull { it.sid == sid } }.map(::item)
            // (no station yet, the first time in the car: the scan instead)
            parent == STATIONS -> if (stations.isEmpty() && loaded) listOf(scanItem()) else stations.map(::item)
            parent == MUXES -> (if (loaded) listOf(scanItem()) else emptyList()) +
                byMux.entries.sortedBy { channelOrder(it.key) }.map { (ch, v) -> folder(MUX + ch, v.first.ifBlank { ch }, ch) }
            parent.startsWith(MUX) -> byMux[parent.removePrefix(MUX)]?.second.orEmpty().map(::item)
            else -> emptyList()
        }
    }

    /** The station list of the server's scans (GET /desktop/stations). */
    fun refresh(): List<Station> {
        val text = MagicDab.local(context, "/desktop/stations") ?: return stations
        try {
            val ensembles = JSONObject(text).optJSONArray("ensembles") ?: return stations
            val all = mutableListOf<Station>()
            val mux = mutableMapOf<String, Pair<String, List<Station>>>()
            for (i in 0 until ensembles.length()) {
                val e = ensembles.getJSONObject(i)
                val ch = e.optString("channel")
                val label = e.optString("label").trim()
                val snr = e.optDouble("snr", 0.0)
                val list = mutableListOf<Station>()
                val services = e.optJSONArray("services") ?: continue
                for (j in 0 until services.length()) {
                    val s = services.getJSONObject(j)
                    // (audio stations only: data services have no codec)
                    if (s.optInt("scids", 0) != 0 || s.optString("codec").isBlank()) continue
                    val logo = s.optString("logo").takeIf { it.isNotBlank() && it != "null" }
                    list += Station(ch, s.optLong("sid"), s.optString("label").trim(), label, snr, logo)
                }
                mux[ch] = label to list.sortedBy { it.label.lowercase(Locale.ROOT) }
                all += list
            }
            // one entry per station: where it was received best
            stations = all.groupBy { it.sid }.values.map { v -> v.maxBy { it.snr } }.sortedBy { it.label.lowercase(Locale.ROOT) }
            byMux = mux
            loaded = true
        } catch (e: Exception) {
            Log.w(MagicDab.TAG, "car: station list: $e")
        }
        return stations
    }

    /** The station after (`step` 1) or before (-1) the one with SId [sid], in the A to Z list. */
    fun next(sid: Long?, step: Int): Station? {
        val all = stations.ifEmpty { refresh() }
        // (the steering wheel's keys go through the favourites when there are some)
        val fav = favorites(context).mapNotNull { f -> all.firstOrNull { it.sid == f } }
        val list = if (fav.size >= 2) fav else all
        if (list.isEmpty()) return null
        val i = list.indexOfFirst { it.sid == sid }
        return list[((if (i < 0) 0 else i + step) % list.size + list.size) % list.size]
    }

    /** The name of the station with SId [sid] in the last list (null: not in it). */
    fun label(sid: Long?): String? = stations.firstOrNull { it.sid == sid }?.label?.takeIf { it.isNotEmpty() }

    /** A station by what was said ("play Radio X on MagicDAB"). */
    fun search(query: String): Station? {
        val q = query.trim().lowercase(Locale.ROOT)
        val list = stations.ifEmpty { refresh() }
        if (q.isEmpty()) return list.firstOrNull()
        return list.firstOrNull { it.label.lowercase(Locale.ROOT) == q }
            ?: list.firstOrNull { it.label.lowercase(Locale.ROOT).startsWith(q) }
            ?: list.firstOrNull { q in it.label.lowercase(Locale.ROOT) }
    }

    /** Pictures of the server: a slide or a logo, small enough for the binder. */
    fun picture(path: String): Bitmap? = try {
        val c = URL("http://127.0.0.1:${MagicDab.port(context)}$path").openConnection() as HttpURLConnection
        c.connectTimeout = 1000
        c.readTimeout = 3000
        c.setRequestProperty("x-magicdab-instance", MagicDab.token)
        try {
            if (c.responseCode / 100 != 2) {
                null
            } else {
                val bytes = c.inputStream.use { it.readBytes() }
                BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.let { b ->
                    val scale = 512f / maxOf(b.width, b.height)
                    if (scale >= 1f) b else Bitmap.createScaledBitmap(b, (b.width * scale).toInt().coerceAtLeast(1), (b.height * scale).toInt().coerceAtLeast(1), true)
                }
            }
        } finally {
            c.disconnect()
        }
    } catch (e: Exception) {
        null
    }

    private fun item(s: Station): MediaBrowser.MediaItem {
        // the logo by address (LogoProvider), readable by those who show the lists
        val icon = LogoProvider.uri(s.sid, s.logo)
        LogoProvider.grant(context, icon, ALLOWED)
        val d = MediaDescription.Builder()
            .setMediaId(id(s.channel, s.sid))
            .setTitle(s.label)
            .setSubtitle("${s.ensemble} ${s.channel}".trim())
            .setIconUri(icon)
            .build()
        return MediaBrowser.MediaItem(d, MediaBrowser.MediaItem.FLAG_PLAYABLE)
    }

    /** "Scan the band": played, it starts the scan; the car shows its progress as what plays. */
    private fun scanItem(): MediaBrowser.MediaItem {
        val d = MediaDescription.Builder()
            .setMediaId(SCAN)
            .setTitle(context.getString(R.string.car_scan))
            .setIconBitmap(icon(R.drawable.ic_scan))
            .build()
        return MediaBrowser.MediaItem(d, MediaBrowser.MediaItem.FLAG_PLAYABLE)
    }

    /** A vector of the app as a picture for the car's list. */
    private fun icon(id: Int): Bitmap? = context.getDrawable(id)?.let { d ->
        val b = Bitmap.createBitmap(96, 96, Bitmap.Config.ARGB_8888)
        d.setBounds(0, 0, 96, 96)
        d.draw(Canvas(b))
        b
    }

    private fun folder(id: String, title: String, subtitle: String? = null): MediaBrowser.MediaItem {
        val d = MediaDescription.Builder().setMediaId(id).setTitle(title).setSubtitle(subtitle).build()
        return MediaBrowser.MediaItem(d, MediaBrowser.MediaItem.FLAG_BROWSABLE)
    }

    /** 5A < 5B < ... < 13F. */
    private fun channelOrder(ch: String): Int {
        val n = ch.takeWhile { it.isDigit() }.toIntOrNull() ?: 99
        return n * 10 + (ch.lastOrNull()?.let { it - 'A' } ?: 0)
    }
}
