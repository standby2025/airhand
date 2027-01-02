package app.airhand.android.data

import app.airhand.android.BuildConfig
import org.json.JSONArray
import org.json.JSONObject

/** 地址决定连接、证书、设备和共享凭证的归属。选中哪一项只影响控制端。 */
data class Relay(
    val server: String,
    val fingerprint: String = "",
    val name: String = "",
    val remembered: String? = null,
    val share: Boolean = false,
) {
    val label get() = name.ifBlank { server }
    internal val trusted get() = fingerprint.isNotEmpty() || remembered != null

    fun trustJson(): Any = if (fingerprint.isBlank() && remembered != null) {
        JSONObject().put("server", server).put("fp", remembered)
    } else JSONObject.NULL

    fun toJson(): JSONObject = JSONObject().put("server", server).put("name", name)
        .put("fingerprint", fingerprint).put("remembered", remembered).put("share", share)

    /** 改备注、开关共享或首次记住证书不需要重连控制端。 */
    fun needsRestart(next: Relay?) = next == null || server != next.server || fingerprint != next.fingerprint ||
        (remembered != null && remembered != next.remembered)

    companion object {
        const val MAX_RELAYS = 16
        const val MAX_NAME = 60

        /** 只在新建设置时使用构建参数。删掉最后一项后不会再自动添加。 */
        internal fun seed(address: String = BuildConfig.DEFAULT_SERVER, fp: String = BuildConfig.DEFAULT_SERVER_FP): List<Relay> {
            val server = canonicalAddress(address) ?: return emptyList()
            val pin = normalizeFp(fp) ?: return emptyList()
            return listOf(Relay(server, pin, share = true))
        }

        /** 与桌面 airhand_profile::address 使用同一个命名空间；不在界面线程做 DNS 查询。 */
        fun canonicalAddress(value: String): String? {
            val s = value.trim()
            if (s.length > 512) return null
            val host = s.substringBeforeLast(':', "")
            val port = s.substringAfterLast(':')
            if (host.isEmpty() || port.any { it !in '0'..'9' }) return null
            val number = port.toIntOrNull()?.takeIf { it in 1..65535 } ?: return null
            if (host.startsWith('[') && host.endsWith(']')) {
                val ip = ipv6(host.substring(1, host.length - 1)) ?: return null
                return "[$ip]:$number"
            }
            val domain = host.removeSuffix(".")
            if (domain.all { it in '0'..'9' || it == '.' }) {
                return ipv4(host)?.let { "$host:$number" }
            }
            if (domain.length > 253 || domain.split('.').any { label ->
                    label.length !in 1..63 || label.startsWith('-') || label.endsWith('-') ||
                        label.any { it !in 'a'..'z' && it !in 'A'..'Z' && it !in '0'..'9' && it != '-' }
                }) return null
            return "${domain.lowercase()}:$number"
        }

        fun validAddress(value: String) = canonicalAddress(value) != null

        private fun ipv4(s: String): List<Int>? = s.split('.').takeIf { it.size == 4 }?.map {
            if (it.length !in 1..3 || it.length > 1 && it.startsWith('0') || it.any { c -> c !in '0'..'9' }) return null
            it.toInt().takeIf { n -> n <= 255 } ?: return null
        }

        /** 展开成八组后只压缩最长的连续零（等长时取第一段）。 */
        private fun ipv6(literal: String): String? {
            var ip = literal.substringBefore('%')
            if (':' !in ip) return null
            val scope = if ('%' in literal) {
                val digits = literal.substringAfter('%')
                if (digits.any { it !in '0'..'9' }) return null
                digits.toUIntOrNull() ?: return null
            } else 0u
            if ('.' in ip) {
                val (a, b, c, d) = ipv4(ip.substringAfterLast(':')) ?: return null
                ip = "${ip.substringBeforeLast(':')}:${(a * 256 + b).toString(16)}:${(c * 256 + d).toString(16)}"
            }
            fun groups(part: String): List<Int>? {
                if (part.isEmpty()) return emptyList()
                return part.split(':').map {
                    if (it.length !in 1..4 || it.any { c -> c !in '0'..'9' && c !in 'a'..'f' && c !in 'A'..'F' }) return null
                    it.toInt(16)
                }
            }
            val left = groups(ip.substringBefore("::")) ?: return null
            val right = groups(ip.substringAfter("::", "")) ?: return null
            val missing = 8 - left.size - right.size
            if (missing < 0 || ("::" in ip) != (missing > 0)) return null
            val words = left + List(missing) { 0 } + right
            val suffix = if (scope == 0u) "" else "%$scope"
            if (words.take(5).all { it == 0 } && words[5] == 0xffff) {
                return "::ffff:${words[6] / 256}.${words[6] % 256}.${words[7] / 256}.${words[7] % 256}$suffix"
            }
            var start = 0
            var longest = 1
            var zeros = 0
            for ((i, word) in words.withIndex()) {
                zeros = if (word == 0) zeros + 1 else 0
                if (zeros > longest) {
                    start = i + 1 - zeros
                    longest = zeros
                }
            }
            val parts = words.map { it.toString(16) }
            return if (longest == 1) parts.joinToString(":") + suffix else
                parts.take(start).joinToString(":") + "::" + parts.drop(start + longest).joinToString(":") + suffix
        }

        fun normalizeFp(value: String): String? {
            if (value.length > 512) return null
            if (value.isBlank()) return ""
            val hex = value.filterNot { it == ':' || it.isWhitespace() }.lowercase()
            return hex.takeIf { it.length == 64 && it.all { c -> c in '0'..'9' || c in 'a'..'f' } }
        }

        fun parseList(array: JSONArray?): List<Relay> = buildList {
            if (array == null) return@buildList
            for (i in 0 until array.length()) {
                if (size == MAX_RELAYS) break
                val o = array.optJSONObject(i) ?: continue
                val server = canonicalAddress(o.optString("server")) ?: continue
                if (any { it.server == server }) continue
                val fp = normalizeFp(o.opt("fingerprint") as? String ?: continue) ?: continue
                // 损坏的信任记录不能当成“尚未连接过”。
                val learned = if (!o.has("remembered")) null else
                    normalizeFp(o.opt("remembered") as? String ?: continue)?.ifEmpty { null } ?: continue
                if (fp.isNotEmpty() && learned != null) continue
                val name = o.optString("name").trim()
                if (name.length > MAX_NAME || name.any(Char::isISOControl)) continue
                add(Relay(server, fp, name, learned, share = o.opt("share") == true))
            }
        }
    }
}

val Settings.selectedRelay get() = relay(selectedServer) ?: relays.firstOrNull() ?: Relay("")
fun Settings.relay(address: String) = relays.firstOrNull { it.server == address }

fun Settings.selectRelay(address: String): Settings {
    val server = Relay.canonicalAddress(address) ?: return this
    return if (relay(server) == null) this else copy(selectedServer = server, lanControl = false)
}

/** 在最新的设置上合并修改，不能用打开对话框时的快照覆盖后来记住的证书。 */
fun Settings.withRelay(original: String?, address: String, fp: String, name: String = "", forget: Boolean = false): Settings {
    val old = original?.let { relay(it) ?: return this }
    val addr = Relay.canonicalAddress(address) ?: return this
    val pin = Relay.normalizeFp(fp) ?: return this
    val label = name.trim()
    if (label.length > Relay.MAX_NAME || label.any(Char::isISOControl)) return this
    if (addr != original && relay(addr) != null) return this
    // 新地址总要重新同意共享。清空手填指纹不等于忘记已确认的证书。
    val same = old?.takeIf { it.server == addr }
    val reset = forget && pin.isEmpty()
    val learned = if (reset || pin.isNotEmpty()) null else same?.let { it.fingerprint.ifEmpty { it.remembered } }
    val entry = Relay(addr, pin, label, learned, share = same?.share == true)
    if (old == null) {
        if (relays.size >= Relay.MAX_RELAYS) return this
        return copy(relays = relays + entry, selectedServer = addr)
    }
    return copy(
        relays = relays.map { if (it.server == original) entry else it },
        selectedServer = if (selectedServer == original) addr else selectedServer,
        // 忘记证书后不能把原有密钥交给未经验证的新对端。
        hosts = if (same == null || reset) hosts - old.server else hosts,
    )
}

fun Settings.withoutRelay(address: String): Settings {
    if (relay(address) == null) return this
    val remaining = relays.filterNot { it.server == address }
    return copy(
        relays = remaining,
        selectedServer = if (selectedServer == address) remaining.firstOrNull()?.server.orEmpty() else selectedServer,
        hosts = hosts - address,
    )
}

internal fun Settings.withSharing(server: String, enabled: Boolean) =
    copy(relays = relays.map { if (it.server == server) it.copy(share = enabled) else it })

fun Settings.withTrust(address: String, fp: String): Settings {
    val old = relay(address) ?: return this
    if (old.fingerprint.isNotBlank() || old.remembered != null) return this
    val learned = Relay.normalizeFp(fp)?.ifEmpty { null } ?: return this
    return copy(relays = relays.map { if (it.server == address) it.copy(remembered = learned) else it })
}
