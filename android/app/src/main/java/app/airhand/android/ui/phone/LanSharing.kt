package app.airhand.android.ui.phone

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material.icons.outlined.QrCode
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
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
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import app.airhand.android.AirhandApp
import app.airhand.android.R
import app.airhand.android.core.Code
import app.airhand.android.core.ServerState
import app.airhand.android.data.Lan
import app.airhand.android.data.Settings
import app.airhand.android.host.HostService
import app.airhand.android.host.HostState
import app.airhand.android.host.HostStatus
import app.airhand.android.ui.ConfirmDialog
import app.airhand.android.ui.EditTextDialog
import app.airhand.android.ui.ToggleRow
import kotlinx.coroutines.launch

private enum class LanAction(val title: Int, val text: Int, val confirm: Int, val destructive: Boolean = false) {
    ENABLE(R.string.lan_enable, R.string.lan_enable_hint, R.string.turn_on),
    DISABLE(R.string.lan_disable, R.string.lan_disable_hint, R.string.share_disable, true),
    PAIRING(R.string.share_pairing_new, R.string.lan_new_pairing_hint, R.string.share_pairing_new),
    FORGET(R.string.share_forget_paired_title, R.string.lan_forget_hint, R.string.forget, true),
    KICK(R.string.lan_kick, R.string.lan_kick_hint, R.string.disconnect, true),
}

/** 与中转共享同一份录屏，独立监听、配对和断开。地址只取自当前监听实例。 */
@Composable
internal fun LanSharing(settings: Settings, host: HostStatus, snackbar: SnackbarHostState) {
    val ctx = LocalContext.current
    val app = AirhandApp.instance
    val scope = rememberCoroutineScope()
    val status = host.relays[Lan.SERVER]?.takeIf { host.running && settings.lanEnabled }
    val state = status?.server
    val addresses = status?.takeIf { state == ServerState.Connected }?.lanAddresses.orEmpty()
    val paired = app.pairing.load(Lan.SERVER)?.paired.orEmpty()
    var editingPort by remember(settings.lanPort, host.running, status?.token) { mutableStateOf(false) }
    var showingQr by remember(status?.token, addresses) { mutableStateOf<String?>(null) }
    var changingCode by remember(status?.token, status?.pairing) { mutableStateOf(false) }
    var toggle by remember(settings.lanEnabled, settings.lanPort, host.running, status?.token) { mutableStateOf<LanAction?>(null) }
    var pending by remember(status, paired) { mutableStateOf<LanAction?>(null) }

    fun sameListener(): Boolean {
        val latest = app.settings.value
        val live = HostState.value
        return latest.lanEnabled == settings.lanEnabled && latest.lanPort == settings.lanPort &&
            live.running == host.running && live.relays[Lan.SERVER]?.token == status?.token
    }
    fun current() = sameListener() && HostState.value.relays[Lan.SERVER] == status &&
        app.pairing.load(Lan.SERVER)?.paired.orEmpty() == paired
    fun copy(value: String) {
        if (!current()) return
        app.clipboard.write(value)
        scope.launch { snackbar.showSnackbar(ctx.getString(R.string.copied)) }
    }

    ToggleRow(
        title = stringResource(R.string.lan_direct),
        desc = when {
            !settings.lanEnabled -> stringResource(R.string.lan_sharing_hint)
            !host.running -> stringResource(R.string.share_enabled)
            state is ServerState.Disconnected -> stringResource(R.string.lan_no_address)
            state != ServerState.Connected -> stringResource(R.string.lan_starting)
            addresses.isEmpty() -> stringResource(R.string.lan_no_address)
            else -> stringResource(R.string.lan_address_hint)
        },
        checked = settings.lanEnabled, warning = state is ServerState.Disconnected,
    ) { toggle = if (it) LanAction.ENABLE else LanAction.DISABLE }

    Column(Modifier.padding(horizontal = 12.dp)) {
        TextButton(onClick = { editingPort = true }) {
            Text(stringResource(R.string.lan_port_value, settings.lanPort))
        }
        for (address in addresses) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text(address, Modifier.weight(1f).padding(start = 8.dp), style = MaterialTheme.typography.bodyMedium)
                IconButton(onClick = { copy(address) }) {
                    Icon(Icons.Outlined.ContentCopy, stringResource(R.string.lan_copy_address))
                }
                TextButton(onClick = { if (current()) showingQr = address }) {
                    Icon(Icons.Outlined.QrCode, null)
                    Text(stringResource(R.string.lan_qr), Modifier.padding(start = 6.dp))
                }
            }
        }
    }

    val pairing = status?.pairing
    if (pairing != null && state == ServerState.Connected && !changingCode) {
        PairingCard(
            code = pairing.code, locked = pairing.locked, paired = pairing.paired.size,
            onCopy = { if (!changingCode && !pairing.locked) copy(Code.format(pairing.code)) },
            onNewCode = { pending = LanAction.PAIRING },
            onForget = { pending = LanAction.FORGET },
            description = R.string.lan_pairing_hint,
        )
    } else if (paired.isNotEmpty() && !changingCode) {
        TextButton(onClick = { pending = LanAction.FORGET }, modifier = Modifier.padding(horizontal = 12.dp)) {
            Text(pluralStringResource(R.plurals.share_forget_paired, paired.size, paired.size), color = MaterialTheme.colorScheme.error)
        }
    }
    if (status != null) RelayViewers(status.viewers, R.string.lan_kick) { pending = LanAction.KICK }
    showingQr?.let { LanQrDialog(it) { showingQr = null } }
    if (editingPort) {
        val invalid = stringResource(R.string.lan_port_invalid)
        EditTextDialog(
            title = stringResource(R.string.lan_port), initial = settings.lanPort.toString(),
            keyboardType = KeyboardType.Number, validate = { if (Lan.port(it) == null) invalid else null },
            supporting = stringResource(if (status != null) R.string.lan_port_live else R.string.lan_port_hint),
            onDismiss = { editingPort = false },
            onSave = {
                val port = Lan.port(it) ?: return@EditTextDialog
                editingPort = false
                if (sameListener()) app.updateSettings { it.copy(lanPort = port) }
            },
        )
    }
    val action = toggle ?: pending ?: return
    ConfirmDialog(
        title = stringResource(action.title),
        text = stringResource(when {
            action == LanAction.ENABLE && host.running -> R.string.lan_enable_live
            action == LanAction.DISABLE && host.running -> R.string.lan_disable_live
            else -> action.text
        }),
        confirm = stringResource(action.confirm), destructive = action.destructive,
        onDismiss = { toggle = null; pending = null },
        onConfirm = {
            if ((toggle ?: pending) != action) return@ConfirmDialog
            val valid = if (toggle != null) sameListener() else current()
            toggle = null
            pending = null
            if (!valid) return@ConfirmDialog
            when (action) {
                LanAction.ENABLE, LanAction.DISABLE -> app.updateSettings { it.copy(lanEnabled = action == LanAction.ENABLE) }
                LanAction.PAIRING -> {
                    changingCode = true
                    HostService.newPairingCode(Lan.SERVER)
                }
                LanAction.FORGET -> app.forgetPaired(Lan.SERVER)
                LanAction.KICK -> HostService.kickAll(Lan.SERVER)
            }
        },
    )
}
