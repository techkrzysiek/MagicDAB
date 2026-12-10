package pl.techkrzysiek.magicdab

import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.database.Cursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import java.io.File
import java.io.FileNotFoundException

/**
 * Station logos for Android Auto's lists (CarBrowser): an entry's icon is a
 * content:// address, not a picture (a list of pictures is more than the
 * binder takes). content://pl.techkrzysiek.magicdab.logos/<SId in hex> gives
 * the logo the server has (GET /desktop/logo/<SId>), kept in the cache a day.
 * Not exported: the car (and the system's media controls) get read access to
 * each address handed out (CarBrowser.grant).
 */
class LogoProvider : ContentProvider() {
    companion object {
        const val AUTHORITY = "pl.techkrzysiek.magicdab.logos"
        private const val KEEP_MS = 24 * 3600_000L

        /** [logo]: the server's logo file of the station (/desktop/stations "logo"): a new
         *  logo is a new address, which Android Auto fetches (it keeps what an address gave). */
        fun uri(sid: Long, logo: String? = null): Uri =
            Uri.Builder().scheme("content").authority(AUTHORITY).appendPath(sid.toString(16).uppercase())
                .apply { if (logo != null) appendQueryParameter("v", logo) }
                .build()

        private fun dir(context: Context) = File(context.cacheDir, "car-logos").apply { mkdirs() }

        /** The logo of [sid] ([version]: the server's file of it) in the cache: fetched when
         *  missing or older than a day; null when the server has none. */
        fun file(context: Context, sid: Long, version: String? = null): File? {
            val name = sid.toString(16) + (version?.let { "-" + Integer.toHexString(it.hashCode()) } ?: "")
            val f = File(dir(context), "$name.img")
            val none = File(dir(context), "$name.none")
            val now = System.currentTimeMillis()
            if (f.isFile && now - f.lastModified() < KEEP_MS) return f
            // (no logo there: asked again an hour later at most)
            if (none.isFile && now - none.lastModified() < 3600_000L) return f.takeIf { it.isFile }
            val bytes = MagicDab.localBytes(context, "/desktop/logo/${sid}")
            // (SVG is not a picture the car draws)
            if (bytes == null || bytes.isEmpty() || isSvg(bytes)) {
                none.writeText("")
                return f.takeIf { it.isFile }
            }
            val tmp = File(dir(context), "$name.tmp")
            tmp.writeBytes(bytes)
            tmp.renameTo(f)
            none.delete()
            return f
        }

        private fun isSvg(b: ByteArray): Boolean {
            val head = String(b, 0, minOf(b.size, 256), Charsets.ISO_8859_1).trimStart()
            return head.startsWith("<svg") || (head.startsWith("<?xml") && head.contains("<svg"))
        }

        /** Read access for those who show the car's lists. */
        fun grant(context: Context, uri: Uri, packages: Collection<String>) {
            for (p in packages) {
                runCatching { context.grantUriPermission(p, uri, Intent.FLAG_GRANT_READ_URI_PERMISSION) }
            }
        }
    }

    override fun onCreate(): Boolean = true

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        val sid = uri.lastPathSegment?.toLongOrNull(16) ?: throw FileNotFoundException(uri.toString())
        val ctx = context ?: throw FileNotFoundException(uri.toString())
        val f = file(ctx, sid, uri.getQueryParameter("v")) ?: throw FileNotFoundException(uri.toString())
        return ParcelFileDescriptor.open(f, ParcelFileDescriptor.MODE_READ_ONLY)
    }

    override fun getType(uri: Uri): String = "image/*"

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor? = null

    override fun insert(uri: Uri, values: ContentValues?): Uri? = null

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = 0

    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int = 0
}
