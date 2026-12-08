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
