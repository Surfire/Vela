package app.vela.android.transport

import org.json.JSONObject
import org.json.JSONTokener

/**
 * Compact QR / clipboard pairing payload shared byte-for-byte with macOS/Windows Vela Host:
 * `{"v":1,"name":"<hostName>","lan":"<lanIpv4>","ts":"<tailscaleIpv4>","port":47890,"fp":"<64-hex-sha256>","p2p":"<endpointId>","pairing_token":"<token>"}`
 */
data class VelaPairingPayload(
    val name: String,
    val lanIp: String,
    val tailscaleIp: String,
    val port: Int,
    val fingerprint: String,
    val p2pEndpointId: String = "",
    val hostOs: String = "",
    val pairingToken: String = ""
) {
    companion object {
        const val DEFAULT_PORT: Int = 47890
        private const val SUPPORTED_VERSION: Int = 1

        fun parse(raw: String): VelaPairingPayload? {
            val trimmed = raw.trim()
            if (trimmed.isEmpty() || !trimmed.startsWith("{") || !trimmed.endsWith("}")) {
                return null
            }
            return try {
                val tokener = JSONTokener(trimmed)
                val obj = tokener.nextValue() as? JSONObject ?: return null
                if (tokener.nextClean() != '\u0000') return null

                if (obj.has("v") && !obj.isNull("v")) {
                    val version = obj.optStrictInt("v") ?: return null
                    if (version != SUPPORTED_VERSION) return null
                }

                val name = obj.optCleanString("name") ?: return null
                val lanIp = obj.optCleanString("lan") ?: return null
                val tailscaleIp = obj.optCleanString("ts") ?: return null
                val fpRaw = obj.optCleanString("fp") ?: return null
                val p2pEndpointId = obj.optCleanString("p2p") ?: return null
                val hostOs = (obj.optCleanString("os") ?: "").lowercase()
                val explicitToken = obj.optCleanString("pairing_token") ?: return null
                val shortToken = obj.optCleanString("token") ?: return null
                val pairingToken = explicitToken.ifEmpty { shortToken }

                val port = if (obj.has("port") && !obj.isNull("port")) {
                    obj.optStrictInt("port") ?: return null
                } else {
                    DEFAULT_PORT
                }

                if (port !in 1..65535) return null
                if (lanIp.isEmpty() && tailscaleIp.isEmpty() && p2pEndpointId.isEmpty()) return null
                if (lanIp.any { it.isWhitespace() } ||
                    tailscaleIp.any { it.isWhitespace() } ||
                    p2pEndpointId.any { it.isWhitespace() } ||
                    pairingToken.any { it.isWhitespace() }
                ) return null
                if (fpRaw.isNotEmpty() && !isValidSha256Hex(fpRaw)) return null

                VelaPairingPayload(
                    name = name,
                    lanIp = lanIp,
                    tailscaleIp = tailscaleIp,
                    port = port,
                    fingerprint = fpRaw.lowercase(),
                    p2pEndpointId = p2pEndpointId,
                    hostOs = hostOs,
                    pairingToken = pairingToken
                )
            } catch (_: Throwable) {
                null
            }
        }

        private fun JSONObject.optCleanString(key: String): String? {
            if (!has(key) || isNull(key)) return ""
            val value = get(key)
            if (value !is String) return null
            return value.trim()
        }

        private fun JSONObject.optStrictInt(key: String): Int? {
            val value = get(key)
            return when (value) {
                is Int -> value
                is Long -> if (value in Int.MIN_VALUE..Int.MAX_VALUE) value.toInt() else null
                else -> null
            }
        }

        private fun isValidSha256Hex(fp: String): Boolean {
            if (fp.length != 64) return false
            for (c in fp) {
                val valid = (c in '0'..'9') || (c in 'a'..'f') || (c in 'A'..'F')
                if (!valid) return false
            }
            return true
        }
    }
}
