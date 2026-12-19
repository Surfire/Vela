package app.vela.android.transport

import org.json.JSONArray
import org.json.JSONObject
import org.json.JSONTokener

/**
 * Compact QR / clipboard pairing payload shared across macOS Host, Windows Host, Android Client,
 * and `core/vela-domain`:
 * - Legacy / QR format: `{"v":1,"name":"<hostName>","lan":"<lanIpv4>","ts":"<tailscaleIpv4>","port":47890,"fp":"<64-hex-sha256>","p2p":"<endpointId>","pairing_token":"<token>"}`
 * - Canonical `vela-domain` format: `{"host":"<hostName>","port":47890,"fp":"<64-hex-sha256>","os":"macos","ips":["192.168.1.42","100.64.12.34"],"p2p":"<endpointId>","pairing_token":"<token>"}`
 */
data class VelaPairingPayload(
    val name: String,
    val lanIp: String,
    val tailscaleIp: String,
    val port: Int,
    val fingerprint: String,
    val p2pEndpointId: String = "",
    val hostOs: String = "",
    val pairingToken: String = "",
    val ipv6Ip: String = "",
    val ips: List<String> = listOfNotNull(
        lanIp.takeIf { it.isNotBlank() },
        ipv6Ip.takeIf { it.isNotBlank() && it != lanIp },
        tailscaleIp.takeIf { it.isNotBlank() && it != lanIp && it != ipv6Ip }
    )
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

                val explicitName = obj.optCleanString("name") ?: return null
                val canonicalHost = obj.optCleanString("host") ?: return null
                if (obj.has("host") && !obj.isNull("host") && canonicalHost.isEmpty() && explicitName.isEmpty()) {
                    return null
                }
                val name = explicitName.ifEmpty { canonicalHost }

                val rawLanIp = obj.optNoWhitespaceString("lan") ?: return null
                val rawTsIp = obj.optNoWhitespaceString("ts") ?: return null
                val rawIpv6Ip = obj.optNoWhitespaceString("ipv6") ?: return null
                val parsedIps = obj.optCleanStringList("ips") ?: return null
                val fpRaw = obj.optCleanString("fp") ?: return null
                val p2pEndpointId = obj.optNoWhitespaceString("p2p") ?: return null
                val hostOs = (obj.optCleanString("os") ?: return null).lowercase()
                val explicitToken = obj.optNoWhitespaceString("pairing_token") ?: return null
                val shortToken = obj.optNoWhitespaceString("token") ?: return null
                val pairingToken = explicitToken.ifEmpty { shortToken }

                val port = if (obj.has("port") && !obj.isNull("port")) {
                    obj.optStrictInt("port") ?: return null
                } else {
                    DEFAULT_PORT
                }

                if (port !in 1..65535) return null
                if (rawLanIp.any { it.isWhitespace() } ||
                    rawTsIp.any { it.isWhitespace() } ||
                    rawIpv6Ip.any { it.isWhitespace() } ||
                    p2pEndpointId.any { it.isWhitespace() } ||
                    pairingToken.any { it.isWhitespace() }
                ) return null
                if (fpRaw.isNotEmpty() && !isValidSha256Hex(fpRaw)) return null

                var lanIp = rawLanIp
                var tailscaleIp = rawTsIp
                var ipv6Ip = if (rawIpv6Ip.isNotEmpty()) {
                    ConnectionPathClassifier.normalizeGlobalUnicastIpv6(rawIpv6Ip) ?: rawIpv6Ip
                } else {
                    ""
                }
                for (ip in parsedIps) {
                    val normalizedV6 = ConnectionPathClassifier.normalizeGlobalUnicastIpv6(ip)
                    if (normalizedV6 != null) {
                        if (ipv6Ip.isEmpty()) ipv6Ip = normalizedV6
                    } else if (ConnectionPathClassifier.classify(ip) == ConnectionPathKind.TAILSCALE_DIRECT) {
                        if (tailscaleIp.isEmpty()) tailscaleIp = ip
                    } else {
                        if (lanIp.isEmpty()) lanIp = ip
                    }
                }
                if (lanIp.isNotEmpty() && tailscaleIp.isEmpty()) {
                    val secondary = parsedIps.firstOrNull {
                        it != lanIp && ConnectionPathClassifier.normalizeGlobalUnicastIpv6(it) == null
                    }
                    if (secondary != null) {
                        tailscaleIp = secondary
                    }
                }

                val normalizedIps = ArrayList<String>(parsedIps.size + 3)
                for (ip in parsedIps) {
                    if (ip !in normalizedIps) normalizedIps.add(ip)
                }
                if (lanIp.isNotEmpty() && lanIp !in normalizedIps) normalizedIps.add(lanIp)
                if (ipv6Ip.isNotEmpty() && ipv6Ip !in normalizedIps) normalizedIps.add(ipv6Ip)
                if (tailscaleIp.isNotEmpty() && tailscaleIp !in normalizedIps) normalizedIps.add(tailscaleIp)

                if (lanIp.isEmpty() && tailscaleIp.isEmpty() && ipv6Ip.isEmpty() && p2pEndpointId.isEmpty() && normalizedIps.isEmpty()) {
                    return null
                }

                VelaPairingPayload(
                    name = name,
                    lanIp = lanIp,
                    tailscaleIp = tailscaleIp,
                    port = port,
                    fingerprint = fpRaw.lowercase(),
                    p2pEndpointId = p2pEndpointId,
                    hostOs = hostOs,
                    pairingToken = pairingToken,
                    ipv6Ip = ipv6Ip,
                    ips = normalizedIps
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

        private fun JSONObject.optNoWhitespaceString(key: String): String? {
            if (!has(key) || isNull(key)) return ""
            val value = get(key)
            if (value !is String) return null
            if (value.trim().isEmpty()) return ""
            if (value.any { it.isWhitespace() }) return null
            return value
        }

        private fun JSONObject.optCleanStringList(key: String): List<String>? {
            if (!has(key) || isNull(key)) return emptyList()
            val value = get(key)
            if (value !is JSONArray) return null
            val out = ArrayList<String>(value.length())
            for (i in 0 until value.length()) {
                val item = value.get(i)
                if (item !is String) return null
                if (item.isEmpty()) continue
                if (item.any { it.isWhitespace() }) return null
                if (item !in out) out.add(item)
            }
            return out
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
