package app.airhand.android.host

import app.airhand.android.data.Lan
import app.airhand.android.data.Relay
import app.airhand.android.data.Settings
import app.airhand.android.data.relay
import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID

/** 在录屏授权弹窗返回、前台服务收到启动指令时都核对一次，不能悄悄增加或更换目标。 */
internal fun captureTargets(relays: List<Relay>) = relays.filter { it.share }.mapTo(ArrayList()) {
    "${it.server}\n${it.fingerprint.ifEmpty { it.remembered.orEmpty() }}"
}

internal fun captureTargets(settings: Settings) = captureTargets(settings.relays).apply {
    if (settings.lanEnabled) add("${Lan.SERVER}\n${settings.lanPort}")
}

/** 同一个快照生成界面状态和原生命令。保留 token 就保留 Rust 里正在运行的连接、会话和配对尝试。 */
internal class HostRelays(
    settings: Settings,
    previous: Settings? = null,
    active: Map<String, RelayStatus> = emptyMap(),
) {
    val statuses: Map<String, RelayStatus> = buildMap {
        for (relay in settings.relays) {
            if (!relay.share) continue
            val server = relay.server
            val host = settings.hosts[server]
            val retained = active[server]?.takeIf {
                if (previous == null) return@takeIf false
                val old = previous.relay(server) ?: return@takeIf false
                old.share && !old.needsRestart(relay) && previous.hosts[server]?.identity == host?.identity
            }
            put(server, retained ?: RelayStatus(
                token = UUID.randomUUID().toString(),
                code = host?.reclaim?.takeIf { relay.trusted }?.code?.toString(),
                pairing = host?.pairing,
            ))
        }
        if (settings.lanEnabled) {
            val host = settings.hosts[Lan.SERVER]
            val retained = active[Lan.SERVER]?.takeIf {
                previous?.lanEnabled == true && previous.lanPort == settings.lanPort &&
                    previous.hosts[Lan.SERVER]?.identity == host?.identity
            }
            put(Lan.SERVER, retained ?: RelayStatus(token = UUID.randomUUID().toString(), pairing = host?.pairing))
        }
    }

    val configs = JSONArray().apply {
        for (relay in settings.relays) {
            val status = statuses[relay.server] ?: continue
            val host = settings.hosts[relay.server]
            put(JSONObject()
                .put("server", relay.server)
                .put("token", status.token)
                .put("fingerprint", relay.fingerprint)
                .put("trust", relay.trustJson())
                .put("identity", host?.identity ?: JSONObject.NULL)
                .put("reclaim", host?.reclaim?.takeIf { relay.trusted }?.toJson() ?: JSONObject.NULL)
                .put("pairing", host?.pairing?.toJson() ?: JSONObject.NULL))
        }
        statuses[Lan.SERVER]?.let { status ->
            val host = settings.hosts[Lan.SERVER]
            put(JSONObject()
                .put("server", Lan.SERVER)
                .put("lanPort", settings.lanPort)
                .put("token", status.token)
                .put("identity", host?.identity ?: JSONObject.NULL)
                .put("pairing", host?.pairing?.toJson() ?: JSONObject.NULL))
        }
    }
}
