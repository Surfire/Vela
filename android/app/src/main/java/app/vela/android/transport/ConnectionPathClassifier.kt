package app.vela.android.transport

/**
 * Honest classification of the active transport path reported by `libvela_ffi`.
 */
enum class ConnectionPathKind(val label: String, val isDirect: Boolean) {
    USB_WIRED("USB 有线直连", true),
    LAN_DIRECT("局域网直连", true),
    TAILSCALE_DIRECT("Tailscale 直连", true),
    P2P_DIRECT("P2P 打洞直连", true),
    P2P_RELAY("中继加密连接", false),
    REMOTE_DIRECT("远程直连", true)
}

/**
 * Pure JVM classifier mapping `remoteAddr` strings from `onConnected` into honest user-facing labels.
 */
object ConnectionPathClassifier {

    fun classify(remoteAddr: String): ConnectionPathKind {
        val trimmed = remoteAddr.trim()
        if (trimmed.isEmpty()) return ConnectionPathKind.REMOTE_DIRECT

        val lower = trimmed.lowercase()
        if (lower == "usb:wired" || lower.startsWith("usb:")) return ConnectionPathKind.USB_WIRED
        if (lower.startsWith("p2p:direct:")) return ConnectionPathKind.P2P_DIRECT
        if (lower.startsWith("p2p:relay:")) return ConnectionPathKind.P2P_RELAY

        val host = extractHost(trimmed).lowercase()
        parseIpv4(host)?.let { (a, b, _, _) ->
            return when {
                // Loopback 127.0.0.0/8 (adb reverse USB-C wired bridge)
                a == 127 -> ConnectionPathKind.USB_WIRED
                // RFC 1918 private LAN + link-local
                a == 10 -> ConnectionPathKind.LAN_DIRECT
                a == 172 && b in 16..31 -> ConnectionPathKind.LAN_DIRECT
                a == 192 && b == 168 -> ConnectionPathKind.LAN_DIRECT
                a == 169 && b == 254 -> ConnectionPathKind.LAN_DIRECT
                // RFC 6598 CGNAT 100.64.0.0/10 (Tailscale)
                a == 100 && b in 64..127 -> ConnectionPathKind.TAILSCALE_DIRECT
                else -> ConnectionPathKind.REMOTE_DIRECT
            }
        }

        // IPv6 classification
        if (host.contains(':')) {
            val bare = host.substringBefore('%')
            return when {
                bare.startsWith("fd7a:115c:a1e0:") -> ConnectionPathKind.TAILSCALE_DIRECT
                bare == "::1" -> ConnectionPathKind.USB_WIRED
                bare.startsWith("fe80:") -> ConnectionPathKind.LAN_DIRECT
                bare.startsWith("fc") || bare.startsWith("fd") -> ConnectionPathKind.LAN_DIRECT
                else -> ConnectionPathKind.REMOTE_DIRECT
            }
        }

        return ConnectionPathKind.REMOTE_DIRECT
    }

    /**
     * Normalizes a bare or bracketed global unicast IPv6 literal (`2000::/3`, first hex nibble
     * `2` or `3`) to lowercase unbracketed form, returning `null` for loopback (`::1`), link-local
     * (`fe80::`), ULA (`fc00::/7`), multicast (`ff00::/8`), IPv4, scoped literals (`%`), or whitespace.
     */
    fun normalizeGlobalUnicastIpv6(raw: String): String? {
        val trimmed = raw.trim()
        if (trimmed.isEmpty() || trimmed.any { it.isWhitespace() } || trimmed.contains('%')) return null
        val bare = if (trimmed.startsWith("[") && trimmed.endsWith("]")) {
            trimmed.substring(1, trimmed.length - 1)
        } else if (trimmed.startsWith("[") || trimmed.endsWith("]")) {
            return null
        } else {
            trimmed
        }
        if (bare.isEmpty() || !bare.contains(':') || bare.contains('.')) return null
        if (!bare.all { ch -> ch in '0'..'9' || ch in 'a'..'f' || ch in 'A'..'F' || ch == ':' }) {
            return null
        }
        val lower = bare.lowercase()
        // Reject leading "::" (loopback, unspecified, IPv4-mapped) and require non-empty first hextet
        if (lower.startsWith(":")) return null
        // Allow at most one "::" compression marker and no ":::"
        if (lower.contains(":::")) return null
        val doubleColonIdx = lower.indexOf("::")
        if (doubleColonIdx >= 0 && lower.indexOf("::", doubleColonIdx + 2) >= 0) return null

        val firstColon = lower.indexOf(':')
        if (firstColon !in 1..4) return null
        val firstHextet = lower.substring(0, firstColon).toIntOrNull(16) ?: return null
        // Global unicast 2000::/3 corresponds to first hextet in 0x2000..0x3FFF
        if (firstHextet !in 0x2000..0x3FFF) return null

        // Validate remaining hextet lengths (1..4 hex chars) and group count (<=8, or exactly 8 without "::")
        val groups = lower.split(':')
        val hasCompression = doubleColonIdx >= 0
        if (!hasCompression && groups.size != 8) return null
        if (hasCompression && groups.count { it.isNotEmpty() } >= 8) return null
        for (g in groups) {
            if (g.length > 4) return null
        }
        return lower
    }

    fun isGlobalUnicastIpv6(raw: String): Boolean = normalizeGlobalUnicastIpv6(raw) != null

    /**
     * Formats a host/IP literal with [port], ALWAYS bracketing bare IPv6 literals (`[240e:...]:47890`).
     * Preserves an existing explicit port (`host:port` or `[ipv6]:port`).
     */
    fun formatHostPort(rawHost: String, port: Int): String {
        val clean = rawHost.trim()
        if (clean.isEmpty()) return ""
        return when {
            clean.startsWith("[") && clean.contains("]:") -> clean
            clean.startsWith("[") && clean.endsWith("]") -> "$clean:$port"
            clean.count { it == ':' } == 1 -> clean
            clean.contains(':') -> "[$clean]:$port"
            else -> "$clean:$port"
        }
    }

    private fun extractHost(addr: String): String {
        if (addr.startsWith("[")) {
            val endBracket = addr.indexOf(']')
            if (endBracket > 1) return addr.substring(1, endBracket)
        }
        val firstColon = addr.indexOf(':')
        val lastColon = addr.lastIndexOf(':')
        return if (firstColon > 0 && firstColon == lastColon) {
            addr.substring(0, firstColon)
        } else {
            addr
        }
    }

    private fun parseIpv4(host: String): IntArray? {
        val parts = host.split('.')
        if (parts.size != 4) return null
        val out = IntArray(4)
        for (i in 0 until 4) {
            val p = parts[i]
            if (p.isEmpty() || p.length > 3) return null
            val v = p.toIntOrNull() ?: return null
            if (v !in 0..255) return null
            out[i] = v
        }
        return out
    }
}
