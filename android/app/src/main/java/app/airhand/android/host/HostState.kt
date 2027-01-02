package app.airhand.android.host

import app.airhand.android.core.ServerState
import app.airhand.android.data.Lan
import app.airhand.android.data.Pairing
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONArray
import org.json.JSONObject

/**
 * 连到本机的设备：`id` 包含本次共享的 token 和会话 id，`key` 是它在端到端握手里的公钥，
 * `safety` 是端到端加密的安全码（对方显示的是同一个），`justPaired`：这次刚用配对码配对
 */
data class Viewer(
    val id: String,
    val key: String,
    val name: String,
    val ip: String,
    val safety: String,
    val justPaired: Boolean = false,
    val viewOnly: Boolean = false,
)

/** 只代表一次注册。同一地址暂停后再启用时 token 也会变化。 */
data class RelayStatus(
    val token: String,
    val server: ServerState = ServerState.Connecting,
    val code: String? = null,
    val pairing: Pairing? = null,
    val viewers: List<Viewer> = emptyList(),
    val lanAddresses: List<String> = emptyList(),
    /** 等待 Rust 确认期间不能因同一次注册中排队的旧事件恢复已清除的凭证。 */
    internal val resettingCode: Boolean = false,
    internal val forgettingPaired: Boolean = false,
) {
    internal fun afterCommand(op: String) = when (op) {
        "newCode" -> copy(code = null, pairing = null, resettingCode = true, forgettingPaired = true)
        "forgetPaired" -> copy(pairing = pairing?.copy(paired = emptyList()), forgettingPaired = true)
        else -> this
    }

    internal fun withPairing(next: Pairing): RelayStatus? {
        if (forgettingPaired && next.paired.isNotEmpty()) return null
        return copy(pairing = next, forgettingPaired = false)
    }

    internal fun withLanAddresses(addresses: JSONArray, port: Int) = copy(lanAddresses =
        (0 until addresses.length()).mapNotNull { index ->
            Lan.address(addresses.opt(index) as? String ?: return@mapNotNull null)
                ?.takeIf { it.substringAfterLast(':') == port.toString() }
        }.distinct()
    )

    internal fun withViewers(list: JSONArray) = copy(viewers = buildList {
        for (i in 0 until list.length()) {
            val v = list.optJSONObject(i) ?: continue
            val id = v.optString("id")
            if (id.isEmpty() || id.any { it !in '0'..'9' }) continue
            add(Viewer(
                "$token:$id", v.optString("key"), v.optString("name"), v.optString("ip"),
                v.optString("safety"), v.optBoolean("justPaired"), v.optBoolean("viewOnly"),
            ))
        }
    })
}

/** 本机作为被控端的状态（界面观察，[HostService] 更新）。只有录屏、编码和声音是全局的。 */
data class HostStatus(
    /** 正在共享（前台服务在运行） */
    val running: Boolean = false,
    val relays: Map<String, RelayStatus> = emptyMap(),
    /** 有人在看画面 */
    val streaming: Boolean = false,
    /** 共享停止的原因（例如在系统里停止了录屏），显示一次 */
    val stoppedReason: String? = null,
    /** 声音共享不了的原因 */
    val audioProblem: String? = null,
) {
    val viewers get() = relays.values.flatMap { it.viewers }

    /** 系统分享菜单不指定目的地，有多个能控制本机的服务器时不广播文件。 */
    internal val clipboardTarget: String?
        get() = relays.entries.singleOrNull { (_, relay) -> relay.viewers.any { !it.viewOnly } }?.key

    /** 包括输入、剪贴板和凭证在内的所有非媒体事件都必须属于当前注册。 */
    internal fun eventServer(event: JSONObject): String? {
        val server = event.opt("server") as? String ?: return null
        val token = event.opt("token") as? String ?: return null
        when (event.optString("type")) {
            "registered", "released", "serverTrust" -> if (server == Lan.SERVER) return null
            "lanAddresses" -> if (server != Lan.SERVER) return null
        }
        return server.takeIf { running && relays[it]?.token == token }
    }

    internal fun command(op: String, server: String?): JSONObject? {
        if (!running) return null
        val cmd = JSONObject().put("op", op)
        if (server == null) return cmd.takeIf { op == "kickAll" }
        if (server == Lan.SERVER && op == "newCode") return null
        val target = relays[server] ?: return null
        return cmd.put("server", server).put("token", target.token)
    }
}

object HostState {
    private val _flow = MutableStateFlow(HostStatus())
    val flow: StateFlow<HostStatus> = _flow.asStateFlow()
    val value get() = _flow.value

    @Synchronized
    fun update(f: (HostStatus) -> HostStatus) {
        _flow.value = f(_flow.value)
    }
}
