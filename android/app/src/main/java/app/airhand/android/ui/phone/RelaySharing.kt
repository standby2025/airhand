package app.airhand.android.ui.phone

import android.content.Intent
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import app.airhand.android.AirhandApp
import app.airhand.android.R
import app.airhand.android.core.Code
import app.airhand.android.core.ServerState
import app.airhand.android.data.PairedDevice
import app.airhand.android.data.Relay
import app.airhand.android.data.Settings
import app.airhand.android.data.relay
import app.airhand.android.host.HostService
import app.airhand.android.host.HostState
import app.airhand.android.host.HostStatus
import app.airhand.android.host.RelayStatus
import app.airhand.android.host.Viewer
import app.airhand.android.ui.ConfirmDialog
import app.airhand.android.ui.Messages
import app.airhand.android.ui.ToggleRow
import app.airhand.android.ui.displayName
import app.airhand.android.ui.theme.Brand
import kotlinx.coroutines.launch

internal fun HostStatus.hosting(relay: Relay) = running && (relay.share || relay.server in relays)

/** 只用该地址本次注册的凭据。更换控制码会先清除已保存的码，再异步释放旧注册。 */
internal data class ShareTarget(val relay: Relay, val running: Boolean, val status: RelayStatus?, val saved: SavedSharing) {
    val active = running && relay.share
    val code = if (active && status?.server == ServerState.Connected) {
        status.code?.takeIf { it == saved.code && Code.parse(it) != null }
    } else null
    val pairingCode = status?.pairing?.takeIf { code != null && !it.locked }?.code
        ?.takeIf { it.length == 6 && it.all { digit -> digit in '0'..'9' } }

    fun sameRegistration(settings: Settings, host: HostStatus) = settings.relay(relay.server) == relay &&
        host.running == running && host.relays[relay.server]?.token == status?.token

    /** 修改凭据、分享或断开时，再核对控制码、配对状态和观看列表。 */
    fun matches(settings: Settings, host: HostStatus, stored: SavedSharing) =
        sameRegistration(settings, host) && host.relays[relay.server] == status && saved == stored
}

/** 设置页还可管理未启动的共享；不取出配对码或控制码密钥。 */
internal data class SavedSharing(val code: String?, val paired: List<PairedDevice>)

internal fun AirhandApp.savedSharing(server: String) =
    SavedSharing(hostCodes.load(server)?.code?.toString(), pairing.load(server)?.paired.orEmpty())

private enum class Action(val title: Int, val text: Int, val button: Int, val destructive: Boolean = false) {
    ENABLE(R.string.share_enable_title, R.string.share_enable_text, R.string.turn_on),
    DISABLE(R.string.share_disable_title, R.string.share_disable_text, R.string.share_disable, true),
    CODE(R.string.share_new_code_title, R.string.share_new_code_text, R.string.share_new_code, true),
    PAIRING(R.string.share_pairing_new, R.string.share_pairing_new_text, R.string.share_pairing_new),
    FORGET(R.string.share_forget_paired_title, R.string.share_forget_paired_text, R.string.forget, true),
    KICK(R.string.share_kick_relay, R.string.share_kick_text, R.string.disconnect, true),
    SEND(R.string.share, R.string.share_send_text, R.string.share),
}

/** 设置页与共享页共用开关、确认和执行逻辑，不依赖远程页选中了哪个服务器。 */
@Composable
internal fun RelaySharing(relay: Relay, host: HostStatus, snackbar: SnackbarHostState, saved: SavedSharing, inSettings: Boolean = false) {
    val app = AirhandApp.instance
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    val address = relay.server
    val status = host.relays[address]
    val target = ShareTarget(relay, host.running, status, saved)
    val code = target.code
    var changingPairing by remember(status?.token, status?.pairing) { mutableStateOf(false) }
    val pairingCode = target.pairingCode.takeUnless { changingPairing }
    val offline = saved.takeUnless { host.hosting(relay) }
    // 重连可能反复切换“连接中 / 失败”，仍应能关闭这一项。
    var toggle by remember(relay, host.running, status?.token) { mutableStateOf<Action?>(null) }
    var pending by remember(target) { mutableStateOf<Action?>(null) }

    fun current() = target.matches(app.settings.value, HostState.value, app.savedSharing(address))
    fun copy(value: String?) {
        if (value == null || !current()) return
        app.clipboard.write(Code.format(value))
        scope.launch { snackbar.showSnackbar(ctx.getString(R.string.copied)) }
    }

    val description = when {
        !relay.share -> stringResource(R.string.share_disabled)
        !host.running -> stringResource(R.string.share_enabled)
        status == null -> stringResource(R.string.server_connecting)
        status.server == ServerState.Connected && code == null -> stringResource(R.string.share_registering)
        else -> Messages.server(ctx, status.server)
    }
    ToggleRow(
        title = if (inSettings) stringResource(R.string.share_title) else relay.displayName,
        desc = description,
        checked = relay.share,
        warning = target.active && status?.server is ServerState.Disconnected,
    ) { enabled -> toggle = if (enabled) Action.ENABLE else Action.DISABLE }

    val paired = offline?.paired?.size ?: status?.pairing?.paired?.size ?: 0
    if (inSettings) {
        val stored = offline?.code
        Column(Modifier.padding(start = 12.dp, end = 12.dp, bottom = 8.dp)) {
            if (stored != null || code != null) {
                TextButton(onClick = { pending = Action.CODE }) {
                    val label = if (code != null) Code.format(code) else stringResource(R.string.settings_saved_code, Code.format(stored.orEmpty()))
                    Text("${stringResource(R.string.share_new_code)} · $label")
                }
            } else if (offline != null) {
                Text(stringResource(R.string.settings_no_code), Modifier.padding(8.dp), style = MaterialTheme.typography.bodySmall)
            }
            if (paired > 0) {
                TextButton(onClick = { pending = Action.FORGET }) {
                    Text(pluralStringResource(R.plurals.share_forget_paired, paired, paired), color = MaterialTheme.colorScheme.error)
                }
            }
        }
    } else if (target.active && status != null) {
        if (code != null) {
            SharingCard(
                code = code,
                onCopy = { copy(code) },
                onShare = { pending = Action.SEND },
                onNewCode = { pending = Action.CODE },
            )
            if (status.pairing != null && !changingPairing) PairingCard(
                code = pairingCode, locked = status.pairing.locked, paired = paired,
                onCopy = { if (!changingPairing) copy(pairingCode) },
                onNewCode = { pending = Action.PAIRING },
                onForget = { pending = Action.FORGET },
            )
        }
        RelayViewers(status.viewers) { pending = Action.KICK }
    }

    val action = toggle ?: pending ?: return
    val text = when {
        action == Action.ENABLE && target.running -> R.string.share_enable_live
        action == Action.DISABLE && target.running -> R.string.share_disable_live
        action == Action.CODE && offline != null -> R.string.settings_code_reset_text
        action == Action.SEND && pairingCode != null -> R.string.share_send_both_text
        else -> action.text
    }
    ConfirmDialog(
        title = stringResource(action.title),
        text = "${relay.displayName}\n\n${stringResource(text)}",
        confirm = stringResource(action.button),
        destructive = action.destructive,
        onDismiss = { toggle = null; pending = null },
        onConfirm = {
            if ((toggle ?: pending) != action) return@ConfirmDialog
            val valid = if (toggle != null) target.sameRegistration(app.settings.value, HostState.value) else current()
            toggle = null
            pending = null
            if (!valid) return@ConfirmDialog
            when (action) {
                Action.ENABLE, Action.DISABLE -> app.setSharing(address, action == Action.ENABLE)
                Action.CODE -> {
                    app.newHostCode(address)
                    if (offline != null) scope.launch { snackbar.showSnackbar(ctx.getString(R.string.settings_code_reset)) }
                }
                Action.PAIRING -> {
                    changingPairing = true
                    HostService.newPairingCode(address)
                }
                Action.FORGET -> app.forgetPaired(address)
                Action.KICK -> HostService.kickAll(address)
                Action.SEND -> {
                    if (code == null) return@ConfirmDialog
                    // 只发送这个地址和对应的码，不包含本地备注或其他服务器。
                    val message = if (pairingCode == null) {
                        ctx.getString(R.string.share_code_message, Code.format(code), address)
                    } else {
                        ctx.getString(R.string.share_codes_message, Code.format(code), Code.format(pairingCode), address)
                    }
                    val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, message)
                    ctx.startActivity(Intent.createChooser(send, null))
                }
            }
        },
    )
}

@Composable
internal fun RelayViewers(viewers: List<Viewer>, kickLabel: Int = R.string.share_kick_relay, onKick: () -> Unit) {
    HorizontalDivider(Modifier.padding(horizontal = 20.dp))
    Column(Modifier.padding(horizontal = 20.dp, vertical = 12.dp)) {
        Text(
            stringResource(if (viewers.isEmpty()) R.string.share_no_viewers else R.string.share_viewers),
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            style = MaterialTheme.typography.bodyMedium,
        )
        for (viewer in viewers) {
            Row(Modifier.padding(vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                Box(Modifier.size(8.dp).clip(CircleShape).background(Brand.good))
                Spacer(Modifier.width(12.dp))
                Column {
                    Text(viewer.name.ifBlank { stringResource(R.string.unknown_device) }, style = MaterialTheme.typography.bodyLarge)
                    Text(
                        (if (viewer.viewOnly) stringResource(R.string.view_only) + " · " else "") +
                            "${viewer.ip} · " + stringResource(R.string.session_safety, viewer.safety),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
        if (viewers.isNotEmpty()) TextButton(onClick = onKick) {
            Text(stringResource(kickLabel), color = MaterialTheme.colorScheme.error)
        }
    }
}
