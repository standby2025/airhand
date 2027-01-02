package app.airhand.android.data

import org.json.JSONObject
import java.security.SecureRandom

// 与 airhand_link::secure::Identity 一样，X25519 的私钥是 32 个随机字节。
private val random = SecureRandom()
internal fun newIdentity(): String = ByteArray(32).also(random::nextBytes)
    .joinToString("") { (it.toInt() and 0xff).toString(16).padStart(2, '0') }

private fun String.hex(size: Int) = length == size && all { it in '0'..'9' || it in 'a'..'f' }
internal fun validIdentity(key: String) = key.lowercase().takeIf { it.hex(64) && it.any { c -> c != '0' } }

/** 服务器分配的控制码和取回它用的密钥。 */
data class HostCode(val code: Int, val secret: String) {
    internal fun toJson(): JSONObject = JSONObject().put("code", code).put("secret", secret)

    internal companion object {
        fun parse(o: JSONObject): HostCode? {
            val code = o.optInt("code")
            val secret = o.optString("secret")
            return if (code in 100000..999999 && secret.hex(32)) HostCode(code, secret) else null
        }
    }
}

/** 不放进 Relay，避免随备注、列表顺序或选中项移动。暂停共享不删除。 */
data class HostCredentials(
    internal val identity: String,
    internal val reclaim: HostCode? = null,
    internal val pairing: Pairing? = null,
) {
    internal fun toJson(): JSONObject = JSONObject().put("identity", identity)
        .put("reclaim", reclaim?.toJson()).put("pairing", pairing?.toJson())

    override fun toString() = "HostCredentials(…)"

    internal companion object {
        fun parse(o: JSONObject?, relays: List<Relay>, controller: String): Map<String, HostCredentials> = buildMap {
            if (o == null) return@buildMap
            val keys = mutableSetOf(controller)
            for (server in relays.map { it.server } + Lan.SERVER) {
                val saved = o.optJSONObject(server) ?: continue
                val key = validIdentity(saved.optString("identity")) ?: continue
                if (!keys.add(key)) continue
                val code = saved.optJSONObject("reclaim")?.let { HostCode.parse(it) }
                    ?.takeIf { relays.any { relay -> relay.server == server && relay.trusted } }
                val pairing = saved.optJSONObject("pairing")?.let { Pairing.parse(it) }
                    ?.takeIf { it.code.length == 6 && it.code.all { c -> c in '0'..'9' } }
                    ?.let { it.copy(paired = it.paired.filter { peer -> peer.key.hex(64) }.takeLast(64)) }
                put(server, HostCredentials(key, code, pairing))
            }
        }
    }
}

internal fun Settings.withHostIdentities(): Settings {
    val missing = relays.filter { it.share && it.server !in hosts }.map { it.server }.toMutableList()
    if (lanEnabled && Lan.SERVER !in hosts) missing.add(Lan.SERVER)
    if (missing.isEmpty()) return this
    return copy(hosts = hosts + missing.associateWith { HostCredentials(newIdentity()) })
}

internal fun Settings.withHostIdentity(server: String, key: String): Settings {
    val identity = validIdentity(key) ?: return this
    val enabled = if (server == Lan.SERVER) lanEnabled else relay(server)?.share == true
    if (!enabled || server in hosts || identity == controllerIdentity ||
        hosts.values.any { it.identity == identity }) return this
    return copy(hosts = hosts + (server to HostCredentials(identity)))
}

/** 更新已配置地址的凭证，永不根据回调新建服务器。 */
internal fun Settings.updateHost(server: String, edit: (HostCredentials) -> HostCredentials): Settings {
    val saved = hosts[server] ?: return this
    return copy(hosts = hosts + (server to edit(saved)))
}

/** 共享中由 Rust 维护；未共享时设置页也可以查询和重置，和 settings.flow 同步。 */
class HostCodeStore(private val settings: SettingsStore) {
    fun load(server: String): HostCode? = settings.value.hosts[server]?.reclaim

    internal fun reset(server: String) {
        if (server == Lan.SERVER) return
        settings.update { it.updateHost(server) { host -> host.copy(reclaim = null, pairing = null) } }
    }
}

class PairingStore(private val settings: SettingsStore) {
    fun load(server: String): Pairing? = settings.value.hosts[server]?.pairing

    internal fun forget(server: String) {
        settings.update { it.updateHost(server) { host -> host.copy(pairing = host.pairing?.copy(paired = emptyList())) } }
    }
}
