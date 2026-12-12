package app.vela.android.session

import java.util.LinkedHashMap
import java.util.concurrent.atomic.AtomicLong

/**
 * Thumbnail / icon cache domains tracked with independent request tokens and byte budgets.
 */
enum class ThumbnailKind {
    DISPLAY_PREVIEW,
    WINDOW_THUMBNAIL,
    APP_ICON
}

/**
 * Monotonic request tag binding an asynchronous thumbnail/icon request and decode task to a
 * specific `(hostId, connectGeneration, requestToken)` so stale or cross-host responses are
 * strictly rejected without overwriting valid previews.
 */
data class ThumbnailRequestTag(
    val hostId: String,
    val connectGeneration: Int,
    val kind: ThumbnailKind,
    val requestToken: Long
)

/**
 * Visibility-aware per-request budget capping item count, decoded pixel dimensions, and total
 * encoded Base64 bytes accepted from a single host response.
 */
data class ThumbnailRequestBudget(
    val maxItems: Int,
    val maxWidth: Int,
    val maxHeight: Int,
    val maxTotalEncodedBytes: Long,
    val maxSingleEntryEncodedBytes: Long
)

/**
 * Planned thumbnail request combining the monotonic [tag] with the visibility-aware [budget].
 */
data class PlannedThumbnailRequest(
    val tag: ThumbnailRequestTag,
    val budget: ThumbnailRequestBudget
)

/**
 * Pure JVM-testable coordinator for visibility-aware thumbnail request budgeting and
 * `(hostId, connectGeneration, requestToken)` freshness validation.
 */
class ThumbnailRequestBudgeter {
    private val nextToken = AtomicLong(0L)
    private val latestTags = HashMap<Pair<String, ThumbnailKind>, ThumbnailRequestTag>()

    /**
     * Plans a display-preview thumbnail request for [hostId] at [connectGeneration].
     *
     * - When the switcher is visible (`isVisible == true`), caps requested dimensions to fit the
     *   viewport (<= 720x720) and bounds item count to [visibleCount] (1..MAX_DISPLAY_ITEMS).
     * - When warming up in the background (`isVisible == false`), applies tighter warmup bounds
     *   (<= 480x480, <= 2 items, smaller encoded byte budget) to keep control traffic lightweight.
     */
    @Synchronized
    fun planDisplayThumbnailRequest(
        hostId: String,
        connectGeneration: Int,
        isVisible: Boolean,
        visibleCount: Int = 4,
        viewportMaxEdgePx: Int = 720
    ): PlannedThumbnailRequest {
        val safeEdge = if (isVisible) {
            viewportMaxEdgePx.coerceIn(MIN_THUMB_DIM_PX, MAX_DISPLAY_THUMB_DIM_PX)
        } else {
            viewportMaxEdgePx.coerceIn(MIN_THUMB_DIM_PX, WARMUP_DISPLAY_THUMB_DIM_PX)
        }
        val maxItems = if (isVisible) {
            visibleCount.coerceIn(1, MAX_DISPLAY_ITEMS)
        } else {
            visibleCount.coerceIn(1, WARMUP_DISPLAY_ITEMS)
        }
        val totalBytes = if (isVisible) MAX_DISPLAY_RESPONSE_ENCODED_BYTES else WARMUP_DISPLAY_RESPONSE_ENCODED_BYTES
        val budget = ThumbnailRequestBudget(
            maxItems = maxItems,
            maxWidth = safeEdge,
            maxHeight = safeEdge,
            maxTotalEncodedBytes = totalBytes,
            maxSingleEntryEncodedBytes = MAX_SINGLE_DISPLAY_ENCODED_BYTES
        )
        val tag = issueTagLocked(hostId, connectGeneration, ThumbnailKind.DISPLAY_PREVIEW)
        return PlannedThumbnailRequest(tag = tag, budget = budget)
    }

    /**
     * Plans a window-overview thumbnail request for [hostId] at [connectGeneration].
     * Enforces visibility-aware item cap and pixel/byte budgets.
     */
    @Synchronized
    fun planWindowThumbnailRequest(
        hostId: String,
        connectGeneration: Int,
        isVisible: Boolean,
        visibleWindowCount: Int = 12,
        cardWidthPx: Int = DEFAULT_WINDOW_THUMB_WIDTH_PX,
        cardHeightPx: Int = DEFAULT_WINDOW_THUMB_HEIGHT_PX
    ): PlannedThumbnailRequest {
        val maxW = cardWidthPx.coerceIn(MIN_THUMB_DIM_PX, MAX_WINDOW_THUMB_WIDTH_PX)
        val maxH = cardHeightPx.coerceIn(MIN_THUMB_DIM_PX, MAX_WINDOW_THUMB_HEIGHT_PX)
        val maxItems = if (isVisible) {
            visibleWindowCount.coerceIn(1, MAX_WINDOW_ITEMS)
        } else {
            visibleWindowCount.coerceIn(1, WARMUP_WINDOW_ITEMS)
        }
        val budget = ThumbnailRequestBudget(
            maxItems = maxItems,
            maxWidth = maxW,
            maxHeight = maxH,
            maxTotalEncodedBytes = if (isVisible) MAX_WINDOW_RESPONSE_ENCODED_BYTES else WARMUP_WINDOW_RESPONSE_ENCODED_BYTES,
            maxSingleEntryEncodedBytes = MAX_SINGLE_WINDOW_ENCODED_BYTES
        )
        val tag = issueTagLocked(hostId, connectGeneration, ThumbnailKind.WINDOW_THUMBNAIL)
        return PlannedThumbnailRequest(tag = tag, budget = budget)
    }

    /**
     * Returns a conservative budget for lazily pushed host app icons and binds an active token
     * to `(hostId, connectGeneration)`.
     */
    @Synchronized
    fun bindAppIconResponseTag(hostId: String, connectGeneration: Int): PlannedThumbnailRequest {
        val tag = latestTags[hostId to ThumbnailKind.APP_ICON]
            ?.takeIf { it.connectGeneration == connectGeneration }
            ?: issueTagLocked(hostId, connectGeneration, ThumbnailKind.APP_ICON)
        val budget = ThumbnailRequestBudget(
            maxItems = MAX_APP_ICON_ITEMS,
            maxWidth = MAX_APP_ICON_DIM_PX,
            maxHeight = MAX_APP_ICON_DIM_PX,
            maxTotalEncodedBytes = MAX_APP_ICON_RESPONSE_ENCODED_BYTES,
            maxSingleEntryEncodedBytes = MAX_SINGLE_APP_ICON_ENCODED_BYTES
        )
        return PlannedThumbnailRequest(tag = tag, budget = budget)
    }

    /**
     * Returns the current expected tag for an incoming response from `(hostId, connectGeneration)`
     * of [kind]. If a client request was issued for this `(hostId, connectGeneration, kind)`,
     * returns that exact tag; if the host pushed an unsolicited response matching the current
     * generation (and no newer generation invalidated it), mints a fresh generation-bound tag
     * ONLY when [allowUnsolicited] is true.
     */
    @Synchronized
    fun resolveIncomingTag(
        hostId: String,
        connectGeneration: Int,
        kind: ThumbnailKind,
        allowUnsolicited: Boolean = true
    ): ThumbnailRequestTag? {
        val key = hostId to kind
        val existing = latestTags[key]
        if (existing != null) {
            if (existing.connectGeneration != connectGeneration) {
                return if (allowUnsolicited && connectGeneration > existing.connectGeneration) {
                    issueTagLocked(hostId, connectGeneration, kind)
                } else {
                    null
                }
            }
            return existing
        }
        return if (allowUnsolicited) {
            issueTagLocked(hostId, connectGeneration, kind)
        } else {
            null
        }
    }

    /**
     * Validates that a decoded response tagged with [tag] is still fresh for the live session state:
     * - [tag.hostId] must match [expectedSlotGeneration] (`!= null` and `== tag.connectGeneration`).
     * - [tag] must still be the latest token recorded for `(tag.hostId, tag.kind)`.
     * - When [requireActiveHost] is true (e.g. window thumbnails / app icons), [tag.hostId] must
     *   also match [activeHostId] so switching hosts strictly discards in-flight responses.
     */
    @Synchronized
    fun isResponseValid(
        tag: ThumbnailRequestTag,
        activeHostId: String?,
        currentSlotGeneration: Int?,
        requireActiveHost: Boolean
    ): Boolean {
        if (tag.hostId.isBlank()) return false
        if (currentSlotGeneration == null || currentSlotGeneration != tag.connectGeneration) {
            return false
        }
        if (requireActiveHost && activeHostId != tag.hostId) {
            return false
        }
        val latest = latestTags[tag.hostId to tag.kind] ?: return false
        return latest.requestToken == tag.requestToken &&
            latest.connectGeneration == tag.connectGeneration
    }

    /**
     * Invalidates all in-flight thumbnail requests for [hostId] (e.g. on disconnect, reconnect
     * generation bump, or slot close).
     */
    @Synchronized
    fun invalidateHost(hostId: String) {
        for (kind in ThumbnailKind.entries) {
            latestTags.remove(hostId to kind)
        }
    }

    /**
     * Invalidates in-flight requests of a specific [kind] across all hosts (e.g. invalidating
     * window thumbnails on active host switch).
     */
    @Synchronized
    fun invalidateKind(kind: ThumbnailKind) {
        val iterator = latestTags.entries.iterator()
        while (iterator.hasNext()) {
            if (iterator.next().key.second == kind) {
                iterator.remove()
            }
        }
    }

    @Synchronized
    fun clear() {
        latestTags.clear()
    }

    private fun issueTagLocked(
        hostId: String,
        connectGeneration: Int,
        kind: ThumbnailKind
    ): ThumbnailRequestTag {
        val tag = ThumbnailRequestTag(
            hostId = hostId,
            connectGeneration = connectGeneration,
            kind = kind,
            requestToken = nextToken.incrementAndGet()
        )
        latestTags[hostId to kind] = tag
        return tag
    }

    companion object {
        const val MIN_THUMB_DIM_PX = 64
        const val WARMUP_DISPLAY_THUMB_DIM_PX = 480
        const val MAX_DISPLAY_THUMB_DIM_PX = 720
        const val WARMUP_DISPLAY_ITEMS = 2
        const val MAX_DISPLAY_ITEMS = 6
        const val WARMUP_DISPLAY_RESPONSE_ENCODED_BYTES = 384L * 1024L
        const val MAX_DISPLAY_RESPONSE_ENCODED_BYTES = 1024L * 1024L
        const val MAX_SINGLE_DISPLAY_ENCODED_BYTES = 512L * 1024L

        const val DEFAULT_WINDOW_THUMB_WIDTH_PX = 360
        const val DEFAULT_WINDOW_THUMB_HEIGHT_PX = 260
        const val MAX_WINDOW_THUMB_WIDTH_PX = 480
        const val MAX_WINDOW_THUMB_HEIGHT_PX = 360
        const val WARMUP_WINDOW_ITEMS = 4
        const val MAX_WINDOW_ITEMS = 16
        const val WARMUP_WINDOW_RESPONSE_ENCODED_BYTES = 256L * 1024L
        const val MAX_WINDOW_RESPONSE_ENCODED_BYTES = 768L * 1024L
        const val MAX_SINGLE_WINDOW_ENCODED_BYTES = 256L * 1024L

        const val MAX_APP_ICON_ITEMS = 32
        const val MAX_APP_ICON_DIM_PX = 96
        const val MAX_APP_ICON_RESPONSE_ENCODED_BYTES = 256L * 1024L
        const val MAX_SINGLE_APP_ICON_ENCODED_BYTES = 64L * 1024L

        /**
         * Filters parsed items against [budget] BEFORE Base64/bitmap decoding:
         * - Skips empty entries or single entries exceeding `maxSingleEntryEncodedBytes`.
         * - Stops adding entries once `maxItems` or `maxTotalEncodedBytes` would be exceeded.
         */
        fun <T> enforceResponseBudget(
            items: List<T>,
            budget: ThumbnailRequestBudget,
            encodedCharsOf: (T) -> Int
        ): List<T> {
            if (items.isEmpty() || budget.maxItems <= 0 || budget.maxTotalEncodedBytes <= 0L) {
                return emptyList()
            }
            val accepted = ArrayList<T>(minOf(items.size, budget.maxItems))
            var totalBytes = 0L
            for (item in items) {
                if (accepted.size >= budget.maxItems) break
                val chars = encodedCharsOf(item)
                if (chars <= 0) continue
                val approxBytes = chars.toLong()
                if (approxBytes > budget.maxSingleEntryEncodedBytes) continue
                if (totalBytes + approxBytes > budget.maxTotalEncodedBytes) {
                    continue
                }
                accepted.add(item)
                totalBytes += approxBytes
            }
            return accepted
        }

        /**
         * Computes a power-of-two `BitmapFactory.Options.inSampleSize` so decoded pixels stay
         * within `[maxWidth, maxHeight]` even if the host sent a larger image than requested.
         */
        fun computeInSampleSize(
            srcWidth: Int,
            srcHeight: Int,
            maxWidth: Int,
            maxHeight: Int
        ): Int {
            if (srcWidth <= 0 || srcHeight <= 0 || maxWidth <= 0 || maxHeight <= 0) return 1
            var sampleSize = 1
            while ((srcWidth / sampleSize) > maxWidth || (srcHeight / sampleSize) > maxHeight) {
                sampleSize *= 2
            }
            return sampleSize
        }
    }
}

/**
 * Thread-safe bounded LRU cache with strict entry-count and byte-size caps plus deterministic
 * least-recently-used eviction.
 */
class BoundedThumbnailCache<K : Any, V : Any>(
    val maxEntries: Int,
    val maxBytes: Long
) {
    init {
        require(maxEntries > 0) { "maxEntries must be > 0" }
        require(maxBytes > 0L) { "maxBytes must be > 0" }
    }

    private data class Entry<V>(
        val value: V,
        val sizeBytes: Long
    )

    private val map = LinkedHashMap<K, Entry<V>>(16, 0.75f, true)
    private var totalBytes: Long = 0L
    private var evictions: Long = 0L

    @get:Synchronized
    val size: Int
        get() = map.size

    @get:Synchronized
    val currentBytes: Long
        get() = totalBytes

    @get:Synchronized
    val evictionCount: Long
        get() = evictions

    @Synchronized
    operator fun get(key: K): V? = map[key]?.value

    @Synchronized
    fun containsKey(key: K): Boolean = map.containsKey(key)

    /**
     * Inserts or replaces [key] with [value] accounting for [sizeBytes].
     *
     * - Rejects single entries whose [sizeBytes] exceeds [maxBytes] (returns `false`) without
     *   evicting existing valid entries.
     * - Evicts least-recently-used entries deterministically until both `size <= maxEntries`
     *   and `currentBytes <= maxBytes`.
     */
    @Synchronized
    fun put(key: K, value: V, sizeBytes: Long): Boolean {
        val safeBytes = sizeBytes.coerceAtLeast(1L)
        if (safeBytes > maxBytes) {
            return false
        }
        val prev = map.remove(key)
        if (prev != null) {
            totalBytes = (totalBytes - prev.sizeBytes).coerceAtLeast(0L)
        }
        map[key] = Entry(value, safeBytes)
        totalBytes += safeBytes
        trimToBudgetLocked()
        return true
    }

    /**
     * Inserts [key] only when [key] is not already cached (used for disk preview preloads so
     * historical disk images never overwrite live in-memory previews).
     */
    @Synchronized
    fun putIfAbsent(key: K, value: V, sizeBytes: Long): Boolean {
        if (map.containsKey(key)) return false
        return put(key, value, sizeBytes)
    }

    /**
     * Atomically applies a batch of [entries] ONLY when [validator] returns `true` (e.g.
     * checking `budgeter.isResponseValid(...)`). Returns the number of entries inserted.
     */
    @Synchronized
    fun putAllIfValid(
        entries: Map<K, Pair<V, Long>>,
        validator: () -> Boolean
    ): Int {
        if (entries.isEmpty() || !validator()) return 0
        var inserted = 0
        for ((k, pair) in entries) {
            if (put(k, pair.first, pair.second)) {
                inserted += 1
            }
        }
        return inserted
    }

    @Synchronized
    fun remove(key: K): V? {
        val removed = map.remove(key) ?: return null
        totalBytes = (totalBytes - removed.sizeBytes).coerceAtLeast(0L)
        return removed.value
    }

    @Synchronized
    fun retainKeys(allowedKeys: Set<K>): Boolean {
        var changed = false
        val it = map.entries.iterator()
        while (it.hasNext()) {
            val e = it.next()
            if (e.key !in allowedKeys) {
                totalBytes = (totalBytes - e.value.sizeBytes).coerceAtLeast(0L)
                it.remove()
                changed = true
            }
        }
        return changed
    }

    @Synchronized
    fun removeMatching(predicate: (K) -> Boolean): Int {
        var removedCount = 0
        val it = map.entries.iterator()
        while (it.hasNext()) {
            val e = it.next()
            if (predicate(e.key)) {
                totalBytes = (totalBytes - e.value.sizeBytes).coerceAtLeast(0L)
                it.remove()
                removedCount += 1
            }
        }
        return removedCount
    }

    @Synchronized
    fun clear() {
        map.clear()
        totalBytes = 0L
    }

    /**
     * Returns an immutable-semantics copy suitable for publishing to Compose state without
     * exposing internal LRU map mutation.
     */
    @Synchronized
    fun snapshot(): Map<K, V> {
        if (map.isEmpty()) return emptyMap()
        val copy = LinkedHashMap<K, V>(map.size)
        for ((k, entry) in map) {
            copy[k] = entry.value
        }
        return copy
    }

    private fun trimToBudgetLocked() {
        val it = map.entries.iterator()
        while ((map.size > maxEntries || totalBytes > maxBytes) && it.hasNext()) {
            val eldest = it.next()
            totalBytes = (totalBytes - eldest.value.sizeBytes).coerceAtLeast(0L)
            it.remove()
            evictions += 1L
        }
    }
}
