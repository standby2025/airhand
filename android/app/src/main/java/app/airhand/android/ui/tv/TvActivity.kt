package app.airhand.android.ui.tv

import android.content.Intent
import android.os.Bundle
import android.view.KeyEvent as AndroidKeyEvent
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.focusable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.Backspace
import androidx.compose.material.icons.outlined.DeleteOutline
import androidx.compose.material.icons.outlined.Edit
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key as composeKey
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusProperties
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.nativeKeyCode
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.airhand.android.AirhandApp
import app.airhand.android.R
import app.airhand.android.controller.RemoteSession
import app.airhand.android.controller.SessionMode
import app.airhand.android.core.Code
import app.airhand.android.core.Native
import app.airhand.android.core.UpdateChannel
import app.airhand.android.core.UpdateState
import app.airhand.android.data.AppLanguage
import app.airhand.android.data.Lan
import app.airhand.android.data.Relay
import app.airhand.android.data.SavedDevice
import app.airhand.android.core.RoutePolicy
import app.airhand.android.data.SettingsStore
import app.airhand.android.data.relay
import app.airhand.android.data.selectRelay
import app.airhand.android.ui.AirhandActivity
import app.airhand.android.ui.StorageWarning
import app.airhand.android.ui.EditTextDialog
import app.airhand.android.ui.Logo
import app.airhand.android.ui.Messages
import app.airhand.android.ui.OsAvatar
import app.airhand.android.ui.PROJECT_URL
import app.airhand.android.ui.ServerPill
import app.airhand.android.ui.UpdateProxyDialog
import app.airhand.android.ui.displayName
import app.airhand.android.ui.languageName
import app.airhand.android.ui.openProjectPage
import app.airhand.android.ui.phone.ServerDialog
import app.airhand.android.ui.phone.canRenameDevice
import app.airhand.android.ui.rememberAppLanguage
import app.airhand.android.ui.session.SessionActivity
import app.airhand.android.ui.theme.AirhandTheme
import app.airhand.android.ui.theme.Brand
import app.airhand.android.ui.theme.Mono
import app.airhand.android.ui.updateProxyName
import kotlinx.coroutines.delay

/**
 * 电视上的主界面（从电视桌面打开）：只能看别的设备的画面。
 *
 * 左边输入控制码（屏幕上的数字键盘，遥控器的数字键也可以直接输），右边是最近连接过的设备
 * （右边的垃圾桶 / 长按确认键 / 菜单键删除）。
 * 全部可以用方向键 + 确认键操作；右上角是设置（服务器、本机名称、语言等）。
 */
class TvActivity : AirhandActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // 自动检查更新（打开了的话，最多 6 小时一次）：找到了的话设置按钮上写着，设置里更新
        AirhandApp.instance.updater.autoCheck()
        setContent {
            AirhandTheme(dark = true) {
                var settings by remember { mutableStateOf(false) }
                // Surface 提供文字的默认颜色（深色背景上的浅色字）
                Surface(color = MaterialTheme.colorScheme.background, modifier = Modifier.fillMaxSize()) {
                    Column {
                        StorageWarning()
                        if (settings) TvSettings(onBack = { settings = false }) else TvHome(onSettings = { settings = true })
                    }
                }
            }
        }
    }
}

@Composable
private fun TvHome(onSettings: () -> Unit) {
    val app = AirhandApp.instance
    val ctx = LocalContext.current
    val settings by app.settings.flow.collectAsState()
    val client = app.controller
    val address = client.address
    val selected = settings.relay(address)?.takeIf { settings.controllerServer == address }
    val lan = address == Lan.SERVER && settings.controllerServer == address
    val server by composeKey(client) { client.server.collectAsState() }
    val presence by composeKey(client) { client.devicePresence.collectAsState() }
    val devices = app.devices.flow.collectAsState().value.filter { (lan || selected != null) && it.server.equals(address, true) }
    val active by app.session.collectAsState()
    val session = active?.takeIf { it.server == address }
    val phase = active?.let { composeKey(it) { it.phase.collectAsState().value } }
    var code by remember(client) { mutableStateOf("") }
    var lanAddress by remember { mutableStateOf("") }
    var editingAddress by remember(client) { mutableStateOf(false) }
    var error by remember(client) { mutableStateOf<String?>(null) }
    val firstKey = remember { FocusRequester() }
    var opened by remember { mutableStateOf<RemoteSession?>(null) }
    var deleting by remember(client) { mutableStateOf<SavedDevice?>(null) }
    // 对方要配对码（或者对方的身份变了，要重新配对）：数字键盘输入的是这个控制码的配对码
    var pairingFor by remember(client) { mutableStateOf<String?>(null) }
    // 每台设备卡片的焦点：删掉一台之后把焦点放到旁边那一台上（不然焦点丢了，遥控器按不动）
    val cardFocus = remember(client) { HashMap<String, FocusRequester>() }
    var refocus by remember(client) { mutableStateOf<String?>(null) }

    LaunchedEffect(client, pairingFor) { runCatching { firstKey.requestFocus() } }
    LaunchedEffect(active, phase, client) {
        val s = active ?: return@LaunchedEffect
        if (s !== session) {
            if (phase is RemoteSession.Phase.Failed) app.endSession(s)
            return@LaunchedEffect
        }
        when (phase) {
            is RemoteSession.Phase.Live -> if (opened !== s) {
                opened = s
                ctx.startActivity(Intent(ctx, SessionActivity::class.java))
            }
            is RemoteSession.Phase.Failed -> {
                error = Messages.problem(ctx, phase.reason)
                if (phase.reason.needsPairing) {
                    pairingFor = s.code
                    code = ""
                }
                app.endSession(s)
            }
            else -> {}
        }
    }

    val busy = session != null && phase is RemoteSession.Phase.Connecting
    val waitingCode = session?.code.takeIf { phase is RemoteSession.Phase.WaitingHost }

    fun connect(c: String) {
        if (app.controller !== client || app.settings.value.controllerServer != address) return
        // 输入的是配对码：带着它连刚才那台
        pairingFor?.let { target ->
            if (c.length != 6) return
            pairingFor = null
            error = null
            code = ""
            app.startSession(target, SessionMode.Tv, pairing = c)
            return
        }
        val parsed = (if (lan) Lan.input(c) else Code.parse(c)) ?: run {
            error = ctx.getString(if (lan) R.string.lan_invalid_address else R.string.problem_invalid_code)
            return
        }
        error = null
        app.startSession(parsed, SessionMode.Tv)
    }

    fun type(d: Char) {
        if ((lan && pairingFor == null) || busy || code.length >= 6) return
        error = null
        code += d
        if (code.length == 6) connect(code)
    }

    BackHandler(enabled = session != null && (busy || waitingCode != null)) { app.endSession(session) }
    // 在输配对码：返回键放弃，变回输控制码
    BackHandler(enabled = pairingFor != null && session == null) {
        pairingFor = null
        code = ""
        error = null
    }

    fun delete(d: SavedDevice) {
        if (app.controller !== client || app.devices.get(d.id) != d) return
        val i = devices.indexOfFirst { it.id == d.id }
        val rest = devices.filter { it.id != d.id }
        // 正在连接 / 等它上线：先停下（不然连上时又会被记进来）
        app.deleteDevice(d.id)
        cardFocus.remove(d.code)
        refocus = rest.getOrNull(i.coerceIn(0, (rest.size - 1).coerceAtLeast(0)))?.code ?: ""
    }

    LaunchedEffect(refocus) {
        val target = refocus ?: return@LaunchedEffect
        // 等对话框关上、列表重新排好
        delay(150)
        runCatching { (cardFocus[target] ?: firstKey).requestFocus() }
        refocus = null
    }

    Row(
        Modifier
            .fillMaxSize()
            .background(MaterialTheme.colorScheme.background)
            .onPreviewKeyEvent { e ->
                if (lan && pairingFor == null) return@onPreviewKeyEvent false
                if (e.type != KeyEventType.KeyDown) return@onPreviewKeyEvent false
                val k = e.key.nativeKeyCode
                when {
                    k in AndroidKeyEvent.KEYCODE_0..AndroidKeyEvent.KEYCODE_9 -> {
                        type('0' + (k - AndroidKeyEvent.KEYCODE_0)); true
                    }
                    k in AndroidKeyEvent.KEYCODE_NUMPAD_0..AndroidKeyEvent.KEYCODE_NUMPAD_9 -> {
                        type('0' + (k - AndroidKeyEvent.KEYCODE_NUMPAD_0)); true
                    }
                    k == AndroidKeyEvent.KEYCODE_DEL -> {
                        code = code.dropLast(1); true
                    }
                    else -> false
                }
            }
            .padding(horizontal = 56.dp, vertical = 28.dp),
    ) {
        // 左：输入控制码
        Column(Modifier.weight(1f).fillMaxHeight().verticalScroll(rememberScrollState())) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Logo(44.dp)
                Spacer(Modifier.width(16.dp))
                Text(stringResource(R.string.app_name), style = MaterialTheme.typography.headlineMedium)
                Spacer(Modifier.width(20.dp))
                if (selected != null) ServerPill(server)
            }
            Spacer(Modifier.height(8.dp))
            if (settings.relays.isNotEmpty()) {
                TvOptions(stringResource(R.string.connect_title)) {
                    TvOption(stringResource(R.string.lan_direct), lan) {
                        app.updateSettings { it.copy(lanControl = true) }
                    }
                    for (relay in settings.relays) {
                        TvOption(relay.displayName, selected?.server == relay.server) {
                            if (selected?.server != relay.server) {
                                code = ""
                                pairingFor = null
                                app.updateSettings { it.selectRelay(relay.server) }
                            }
                        }
                    }
                }
            }
            Spacer(Modifier.height(8.dp))
            if (lan && pairingFor == null) {
                Text(stringResource(R.string.lan_connect_hint), color = MaterialTheme.colorScheme.onSurfaceVariant)
                Spacer(Modifier.height(12.dp))
                TvKey(
                    stringResource(if (busy) R.string.cancel else R.string.lan_address),
                    modifier = Modifier.focusRequester(firstKey), wide = true, accent = true,
                ) {
                    if (busy) app.endSession(session) else editingAddress = true
                }
                if (busy) CircularProgressIndicator(Modifier.padding(top = 12.dp).size(32.dp))
                if (lanAddress.isNotBlank()) Text(lanAddress, Modifier.padding(top = 10.dp))
                error?.let { Text(it, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(top = 8.dp)) }
                return@Column
            }
            if (!lan && selected == null) {
                Text(stringResource(if (settings.relays.isEmpty()) R.string.tv_server_empty else R.string.server_choose))
                Spacer(Modifier.height(16.dp))
                TvKey(stringResource(R.string.open_settings), modifier = Modifier.focusRequester(firstKey), wide = true, onClick = onSettings)
                return@Column
            }
            Text(
                if (pairingFor != null) "${stringResource(R.string.pairing_title)} · ${Code.format(pairingFor.orEmpty())}"
                else stringResource(R.string.tv_enter_code),
                style = MaterialTheme.typography.titleLarge,
            )
            Spacer(Modifier.height(2.dp))
            Text(
                stringResource(if (pairingFor != null) R.string.pairing_hint else R.string.tv_enter_code_hint),
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = if (pairingFor != null) 3 else 1,
            )
            Spacer(Modifier.height(6.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                for (i in 0 until 6) {
                    if (i == 3) Spacer(Modifier.width(8.dp))
                    Box(
                        Modifier
                            .size(width = 50.dp, height = 56.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(MaterialTheme.colorScheme.surfaceContainerHighest)
                            .border(
                                2.dp,
                                if (error != null) MaterialTheme.colorScheme.error else if (i == code.length) MaterialTheme.colorScheme.primary else Color.Transparent,
                                RoundedCornerShape(12.dp),
                            ),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(code.getOrNull(i)?.toString() ?: "", fontFamily = Mono, fontSize = 30.sp, fontWeight = FontWeight.SemiBold)
                    }
                }
                if (busy) {
                    Spacer(Modifier.width(20.dp))
                    CircularProgressIndicator(Modifier.size(32.dp))
                }
            }
            Text(
                error ?: "",
                color = if (error != null) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 6.dp),
            )
            Spacer(Modifier.height(6.dp))
            // 数字键盘
            val rows = listOf("123", "456", "789")
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                rows.forEachIndexed { r, row ->
                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        row.forEachIndexed { c, d ->
                            TvKey(d.toString(), if (r == 0 && c == 0) Modifier.focusRequester(firstKey) else Modifier) { type(d) }
                        }
                    }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    TvKey(icon = Icons.AutoMirrored.Outlined.Backspace) { code = code.dropLast(1); error = null }
                    TvKey("0") { type('0') }
                    TvKey(stringResource(R.string.connect), accent = true, enabled = code.length == 6 && !busy, wide = true) { connect(code) }
                }
            }
        }

        Spacer(Modifier.width(56.dp))

        // 右：最近连接
        Column(Modifier.weight(1f).fillMaxHeight()) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(stringResource(R.string.tv_recent), style = MaterialTheme.typography.titleLarge, modifier = Modifier.weight(1f))
                // 找到了新版本：设置按钮上写着（在设置里更新）
                val update by app.updater.state.collectAsState()
                val settingsLabel = (update as? UpdateState.Available)?.let { stringResource(R.string.update_found, it.release.version) }
                    ?: stringResource(R.string.tab_settings)
                TvKey(settingsLabel, icon = Icons.Outlined.Settings, accent = update is UpdateState.Available, wide = true) { onSettings() }
            }
            Spacer(Modifier.height(16.dp))
            if (lan || selected != null) {
                Text(selected?.displayName ?: stringResource(R.string.lan_direct), style = MaterialTheme.typography.titleMedium)
                Spacer(Modifier.height(8.dp))
            }
            if (devices.isEmpty()) {
                Text(stringResource(R.string.tv_recent_empty), color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            LazyColumn(Modifier.weight(1f, fill = false), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                items(devices, key = { it.id }) { d ->
                    val focus = cardFocus.getOrPut(d.code) { FocusRequester() }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        TvDeviceCard(
                            d,
                            online = presence[d.code],
                            waiting = waitingCode == d.code,
                            connecting = busy && session.code == d.code,
                            modifier = Modifier.weight(1f).focusRequester(focus),
                            onDelete = { deleting = d },
                        ) {
                            // 点最近设备不能把它的控制码当作另一台设备的配对码。
                            pairingFor = null
                            code = ""
                            if (waitingCode == d.code) app.endSession(session) else connect(d.code)
                        }
                        Spacer(Modifier.width(14.dp))
                        TvKey(icon = Icons.Outlined.DeleteOutline) { deleting = d }
                    }
                }
            }
            if (devices.isNotEmpty()) {
                Spacer(Modifier.height(10.dp))
                Text(stringResource(R.string.tv_device_delete_hint), color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
            }
        }
    }

    if (editingAddress && lan) {
        val invalid = stringResource(R.string.lan_invalid_address)
        EditTextDialog(
            title = stringResource(R.string.lan_address), initial = lanAddress,
            placeholder = "192.168.1.2:4434", supporting = stringResource(R.string.lan_connect_hint),
            keyboardType = KeyboardType.Uri, confirmLabel = stringResource(R.string.connect),
            validate = { if (Lan.input(it) == null) invalid else null },
            onDismiss = { editingAddress = false },
            onSave = {
                lanAddress = Lan.input(it) ?: return@EditTextDialog
                editingAddress = false
                connect(lanAddress)
            },
        )
    }
    deleting?.let { d ->
        val focus = remember { FocusRequester() }
        AlertDialog(
            onDismissRequest = { deleting = null },
            title = { Text(stringResource(R.string.device_delete_title)) },
            text = {
                val name = d.title().ifBlank { Code.format(d.code) }
                Text(if (lan) stringResource(R.string.lan_delete_text, name)
                    else "${d.server}\n\n" + stringResource(R.string.device_delete_text, name))
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        deleting = null
                        delete(d)
                    },
                    modifier = Modifier.focusRequester(focus),
                ) { Text(stringResource(R.string.delete), color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = { TextButton(onClick = { deleting = null }) { Text(stringResource(R.string.cancel)) } },
        )
        LaunchedEffect(Unit) {
            delay(100)
            runCatching { focus.requestFocus() }
        }
    }
}

/**
 * 一台保存的设备。确认键：连接；长按确认键 / 菜单键：删除（松开之后才弹出确认，
 * 免得这次的松开落到对话框的按钮上）
 */
@Composable
private fun TvDeviceCard(
    d: SavedDevice,
    online: Boolean?,
    waiting: Boolean,
    connecting: Boolean,
    modifier: Modifier = Modifier,
    onDelete: () -> Unit,
    onClick: () -> Unit,
) {
    val ctx = LocalContext.current
    var focused by remember { mutableStateOf(false) }
    val longPress = remember { booleanArrayOf(false) }
    Row(
        modifier
            .fillMaxWidth()
            .scale(if (focused) 1.03f else 1f)
            .clip(RoundedCornerShape(18.dp))
            .background(if (focused) MaterialTheme.colorScheme.surfaceContainerHighest else MaterialTheme.colorScheme.surfaceContainer)
            .border(2.dp, if (focused) Color.White else Color.Transparent, RoundedCornerShape(18.dp))
            .onFocusChanged { focused = it.isFocused }
            .onPreviewKeyEvent { e ->
                val k = e.key.nativeKeyCode
                when {
                    k == AndroidKeyEvent.KEYCODE_MENU -> {
                        if (e.type == KeyEventType.KeyUp) onDelete()
                        true
                    }
                    k == AndroidKeyEvent.KEYCODE_DPAD_CENTER || k == AndroidKeyEvent.KEYCODE_ENTER || k == AndroidKeyEvent.KEYCODE_NUMPAD_ENTER -> {
                        when (e.type) {
                            // 按住不放时系统会重复发按下事件（大约半秒之后）：算长按
                            KeyEventType.KeyDown -> longPress[0] = e.nativeKeyEvent.repeatCount > 0
                            KeyEventType.KeyUp -> {
                                if (longPress[0]) onDelete() else onClick()
                                longPress[0] = false
                            }
                        }
                        true
                    }
                    else -> false
                }
            }
            .focusable()
            .padding(16.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        OsAvatar(d.hostOs, 52.dp, online = if (waiting || connecting) null else online)
        Spacer(Modifier.width(16.dp))
        Column(Modifier.weight(1f)) {
            Text(d.title().ifBlank { Code.format(d.code) }, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Text(
                listOf(Code.format(d.code), d.hostOs, Messages.ago(ctx, d.lastUsed)).filter { it.isNotBlank() }.joinToString(" · "),
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                style = MaterialTheme.typography.bodyMedium,
                maxLines = 1,
            )
            if (waiting) Text(stringResource(R.string.device_waiting_tv), color = Brand.warn, style = MaterialTheme.typography.bodyMedium)
        }
        if (connecting) CircularProgressIndicator(Modifier.size(28.dp))
    }
}

/** 遥控器的确认键 / 回车 = 点击 */
fun Modifier.clickOnCenter(onClick: () -> Unit): Modifier = onPreviewKeyEvent { e ->
    val k = e.key.nativeKeyCode
    if (k == AndroidKeyEvent.KEYCODE_DPAD_CENTER || k == AndroidKeyEvent.KEYCODE_ENTER || k == AndroidKeyEvent.KEYCODE_NUMPAD_ENTER) {
        if (e.type == KeyEventType.KeyUp) onClick()
        true
    } else {
        false
    }
}

@Composable
private fun TvKey(
    label: String? = null,
    modifier: Modifier = Modifier,
    icon: ImageVector? = null,
    accent: Boolean = false,
    enabled: Boolean = true,
    wide: Boolean = false,
    height: androidx.compose.ui.unit.Dp = 48.dp,
    onClick: () -> Unit,
) {
    var focused by remember { mutableStateOf(false) }
    val bg = when {
        focused -> Color.White
        accent && enabled -> MaterialTheme.colorScheme.primary
        else -> MaterialTheme.colorScheme.surfaceContainerHigh
    }
    val fg = when {
        focused -> Color(0xFF0B0D14)
        !enabled -> MaterialTheme.colorScheme.onSurface.copy(alpha = 0.4f)
        else -> MaterialTheme.colorScheme.onSurface
    }
    Row(
        modifier
            .height(height)
            .then(if (wide) Modifier else Modifier.width(if (label != null && label.length > 1) 120.dp else 76.dp))
            .scale(if (focused) 1.06f else 1f)
            .clip(RoundedCornerShape(14.dp))
            .background(bg)
            .onFocusChanged { focused = it.isFocused }
            .clickOnCenter { if (enabled) onClick() }
            .focusable()
            .padding(horizontal = 18.dp),
        horizontalArrangement = Arrangement.Center,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        icon?.let { Icon(it, label, tint = fg) }
        if (icon != null && label != null && wide) Spacer(Modifier.width(10.dp))
        if (label != null && (icon == null || wide)) Text(label, color = fg, fontSize = 22.sp, fontWeight = FontWeight.Medium)
    }
}

@Composable
private fun TvSettings(onBack: () -> Unit) {
    val app = AirhandApp.instance
    val ctx = LocalContext.current
    val s by app.settings.flow.collectAsState()
    var editingServer by remember { mutableStateOf<String?>(null) }
    var route by remember { mutableStateOf(s.route) }
    var name by remember { mutableStateOf(s.deviceName) }
    val currentLanguage by rememberAppLanguage()
    var language by remember(currentLanguage) { mutableStateOf(currentLanguage) }
    val defaultName = remember { SettingsStore.defaultDeviceName(app) }
    // 从首页的「发现新版本」进入时直接选中更新；后台检查稍后完成时不要抢焦点。
    val focusUpdate = remember { app.updater.enabled && app.updater.state.value is UpdateState.Available }
    val first = remember { FocusRequester() }
    val save = remember { FocusRequester() }
    LaunchedEffect(s.relays.map { it.server }) { runCatching { first.requestFocus() } }
    BackHandler(onBack = onBack)
    editingServer?.let { server ->
        composeKey(server) { ServerDialog(s, server.takeIf { it.isNotEmpty() }, tv = true) { editingServer = null } }
    }

    Column(
        Modifier
            .fillMaxSize()
            .background(MaterialTheme.colorScheme.background)
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 96.dp, vertical = 28.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(stringResource(R.string.tab_settings), style = MaterialTheme.typography.headlineMedium)
            Spacer(Modifier.width(24.dp))
            Text(stringResource(R.string.tv_edit_hint), color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Spacer(Modifier.height(16.dp))
        Text(stringResource(R.string.settings_server), style = MaterialTheme.typography.titleLarge)
        Spacer(Modifier.height(8.dp))
        for (relay in s.relays) composeKey(relay.server) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                val selected = s.controllerServer == relay.server
                TvOption(
                    relay.displayName, selected,
                    if (s.selectedServer == relay.server && !focusUpdate) Modifier.weight(1f).focusRequester(first) else Modifier.weight(1f),
                ) { app.updateSettings { it.selectRelay(relay.server) } }
                TvKey(stringResource(R.string.server_edit), icon = Icons.Outlined.Edit, wide = true) { editingServer = relay.server }
            }
            Spacer(Modifier.height(8.dp))
        }
        if (s.relays.size < Relay.MAX_RELAYS) {
            TvKey(
                stringResource(R.string.server_add), wide = true,
                modifier = if (s.relays.isEmpty() && !focusUpdate) Modifier.focusRequester(first) else Modifier,
            ) { editingServer = "" }
        } else Text(stringResource(R.string.server_limit, Relay.MAX_RELAYS))
        Spacer(Modifier.height(12.dp))
        val canRename = app.canRenameDevice()
        TvTextSetting(
            title = stringResource(R.string.device_name),
            value = name,
            emptyText = defaultName,
            supporting = stringResource(R.string.device_name_hint),
            enabled = canRename,
        ) { name = it }
        if (!canRename) Text(stringResource(R.string.device_name_in_use), color = MaterialTheme.colorScheme.onSurfaceVariant)
        Spacer(Modifier.height(12.dp))
        TvOptions(stringResource(R.string.route_preference)) {
            RoutePolicy.entries.forEach { option ->
                TvOption(stringResource(Messages.routeName(option)), route == option, Modifier) { route = option }
            }
        }
        Text(stringResource(Messages.routeHint(route)), color = MaterialTheme.colorScheme.onSurfaceVariant)
        Spacer(Modifier.height(12.dp))
        TvOptions(stringResource(R.string.settings_language)) {
            AppLanguage.entries.forEach { option ->
                TvOption(languageName(option), language == option, Modifier.focusProperties { down = save }) {
                    language = option
                }
            }
        }
        Spacer(Modifier.height(16.dp))
        Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
            TvKey(
                stringResource(R.string.save),
                modifier = Modifier.focusRequester(save),
                accent = true,
                enabled = name.trim() == s.deviceName || canRename,
                wide = true,
            ) {
                app.updateSettings {
                    it.copy(route = route, deviceName = if (app.canRenameDevice()) name.trim() else it.deviceName)
                }
                if (language != currentLanguage) app.language = language
                onBack()
            }
            TvKey(stringResource(R.string.cancel), wide = true) { onBack() }
        }
        if (app.updater.enabled) TvUpdate(if (focusUpdate) Modifier.focusRequester(first) else Modifier)
        Spacer(Modifier.height(24.dp))
        Text(stringResource(R.string.data_note), color = MaterialTheme.colorScheme.onSurfaceVariant)
        Text(
            stringResource(R.string.version_value, app.packageManager.getPackageInfo(app.packageName, 0).versionName ?: "", Native.protocolVersion()),
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(Modifier.height(12.dp))
        TvKey(PROJECT_URL, wide = true) { openProjectPage(ctx) }
    }
}

/** 浏览时只聚焦普通按钮。按确认才创建输入框，完成后只改草稿，按“保存”才生效。 */
@Composable
internal fun TvTextSetting(
    title: String,
    value: String,
    supporting: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    emptyText: String = "",
    keyboardType: KeyboardType = KeyboardType.Text,
    validate: (String) -> String? = { null },
    onChange: (String) -> Unit,
) {
    var editing by remember { mutableStateOf(false) }
    var focused by remember { mutableStateOf(false) }
    val colors = MaterialTheme.colorScheme
    val fg = if (focused) colors.background else colors.onSurface
    val error = validate(value)
    Row(
        modifier
            .fillMaxWidth()
            .padding(vertical = 4.dp)
            .clip(RoundedCornerShape(14.dp))
            .background(if (focused) Color.White else colors.surfaceContainerHigh)
            .onFocusChanged { focused = it.isFocused }
            .clickable(enabled = enabled, role = Role.Button) { editing = true }
            .padding(horizontal = 18.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f).padding(end = 16.dp)) {
            Text(title, color = fg, style = MaterialTheme.typography.titleMedium)
            Text(
                error ?: value.ifBlank { emptyText },
                color = if (error != null) colors.error else fg.copy(alpha = 0.75f),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        if (enabled) Icon(Icons.Outlined.Edit, null, tint = fg)
    }
    if (editing) {
        EditTextDialog(
            title = title,
            initial = value,
            supporting = supporting,
            placeholder = emptyText,
            keyboardType = keyboardType,
            validate = validate,
            confirmLabel = stringResource(R.string.tv_done),
            onDismiss = { editing = false },
            onSave = {
                onChange(it.trim())
                editing = false
            },
        )
    }
}

/** 电视的设置里的自动更新（见 core/Update.kt）：现在怎么样、一个按钮（检查 / 更新 / 继续安装）、更新通道、自动检查（马上生效） */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun TvUpdate(actionModifier: Modifier) {
    val app = AirhandApp.instance
    val ctx = LocalContext.current
    val updater = app.updater
    val state by updater.state.collectAsState()
    val s by app.settings.flow.collectAsState()
    val release = state.release
    val editable = state !is UpdateState.Downloading && state !is UpdateState.Installing
    var proxyDialog by remember { mutableStateOf(false) }
    if (proxyDialog) UpdateProxyDialog(s.updateProxy) { proxyDialog = false }
    Spacer(Modifier.height(24.dp))
    Text(stringResource(R.string.update_title), style = MaterialTheme.typography.titleLarge)
    Spacer(Modifier.height(8.dp))
    Text(Messages.update(ctx, state), color = if (state is UpdateState.Failed) Brand.warn else MaterialTheme.colorScheme.onSurfaceVariant)
    Spacer(Modifier.height(12.dp))
    FlowRow(horizontalArrangement = Arrangement.spacedBy(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        val action = when {
            state is UpdateState.Installing -> stringResource(R.string.update_continue)
            release != null && updater.canInstall -> stringResource(R.string.update_install, release.version)
            release != null -> stringResource(R.string.update_download, release.version)
            else -> stringResource(R.string.update_check)
        }
        TvKey(action, actionModifier, accent = release != null, enabled = state !is UpdateState.Checking && state !is UpdateState.Downloading, wide = true) {
            if (release != null || state is UpdateState.Installing) updater.install(ctx) else updater.check()
        }
        val channel = if (s.updateChannel == UpdateChannel.STABLE) R.string.update_channel_stable else R.string.update_channel_prerelease
        TvKey("${stringResource(R.string.update_channel)}: ${stringResource(channel)}", wide = true, enabled = editable) {
            app.updateSettings {
                it.copy(updateChannel = if (it.updateChannel == UpdateChannel.STABLE) UpdateChannel.PRERELEASE else UpdateChannel.STABLE)
            }
        }
        if (updater.supportsProxy) {
            TvKey("${stringResource(R.string.update_proxy)}: ${updateProxyName(s.updateProxy)}", wide = true, enabled = editable) {
                proxyDialog = true
            }
        }
        TvKey("${stringResource(R.string.update_auto)}: ${stringResource(if (s.checkUpdates) R.string.on else R.string.off)}", wide = true) {
            app.updateSettings { it.copy(checkUpdates = !it.checkUpdates) }
        }
    }
    Spacer(Modifier.height(8.dp))
    Text(
        stringResource(if (s.updateChannel == UpdateChannel.STABLE) R.string.update_channel_stable_desc else R.string.update_channel_prerelease_desc),
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
    if (release != null) Text(stringResource(R.string.update_restart_note), color = MaterialTheme.colorScheme.onSurfaceVariant)
}
