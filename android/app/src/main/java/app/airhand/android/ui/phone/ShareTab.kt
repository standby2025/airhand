package app.airhand.android.ui.phone

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.BatteryAlert
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material.icons.outlined.Notifications
import androidx.compose.material.icons.outlined.Refresh
import androidx.compose.material.icons.automirrored.outlined.ScreenShare
import androidx.compose.material.icons.outlined.Share
import androidx.compose.material.icons.outlined.TouchApp
import androidx.compose.material.icons.outlined.Visibility
import androidx.compose.material.icons.automirrored.outlined.VolumeUp
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import app.airhand.android.AirhandApp
import app.airhand.android.R
import app.airhand.android.core.Code
import app.airhand.android.host.HostService
import app.airhand.android.host.HostState
import app.airhand.android.host.InputService
import app.airhand.android.host.captureTargets
import app.airhand.android.ui.ConfirmDialog
import app.airhand.android.ui.SectionTitle
import app.airhand.android.ui.theme.Brand
import app.airhand.android.ui.theme.CodeStyle
import kotlinx.coroutines.launch

@Composable
fun ShareTab(modifier: Modifier, snackbar: SnackbarHostState, onOpenSettings: () -> Unit) {
    val app = AirhandApp.instance
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    val st by HostState.flow.collectAsState()
    val settings by app.settings.flow.collectAsState()
    var confirmStop by remember(st.running) { mutableStateOf(false) }
    var showA11yGuide by remember { mutableStateOf(false) }
    val perms = rememberPermissions()
    val targets = captureTargets(settings)
    var requested by rememberSaveable { mutableStateOf<ArrayList<String>?>(null) }
    var starting by remember { mutableStateOf(false) }
    LaunchedEffect(st.running, st.stoppedReason) {
        if (st.running || st.stoppedReason != null) starting = false
    }
    fun canStart() = !HostState.value.running && !requested.isNullOrEmpty() &&
        requested == captureTargets(app.settings.value)
    fun cancelled() {
        requested = null
        starting = false
        scope.launch { snackbar.showSnackbar(ctx.getString(R.string.share_cancelled)) }
    }

    val projection = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) { r ->
        val data = r.data
        val approved = requested
        if (r.resultCode == Activity.RESULT_OK && data != null && approved != null && canStart()) {
            requested = null
            starting = true
            runCatching { HostService.start(ctx, r.resultCode, data, approved) }.onFailure { cancelled() }
        } else {
            cancelled()
        }
    }
    fun askProjection() {
        if (!canStart()) return cancelled()
        val mpm = ctx.getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        projection.launch(mpm.createScreenCaptureIntent())
    }
    // 先要通知和录音（声音共享）权限，不管给不给都接着请求录屏
    val startPermissions = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
        perms.refresh()
        askProjection()
    }
    // 单独授权不是开始共享，不要接着弹录屏确认，也不要打断正在运行的共享。
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        perms.refresh()
    }
    fun start() {
        if (starting || requested != null || targets.isEmpty() || HostState.value.running) return
        requested = targets
        HostState.update { it.copy(stoppedReason = null) }
        val needed = buildList {
            if (Build.VERSION.SDK_INT >= 33 && !perms.notifications) add(Manifest.permission.POST_NOTIFICATIONS)
            if (Build.VERSION.SDK_INT >= 29 && !perms.audio) add(Manifest.permission.RECORD_AUDIO)
        }
        if (needed.isNotEmpty()) startPermissions.launch(needed.toTypedArray()) else askProjection()
    }

    SharePage(modifier, running = st.running, onStop = {
        if (HostState.value.viewers.isEmpty()) HostService.stop(ctx) else confirmStop = true
    }) {
        if (!st.running) {
            Card(
                Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp),
                shape = RoundedCornerShape(24.dp),
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
            ) {
                Column(Modifier.padding(20.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        Box(
                            Modifier.size(44.dp).clip(CircleShape).background(Brand.gradient),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(Icons.AutoMirrored.Outlined.ScreenShare, null, tint = androidx.compose.ui.graphics.Color.White)
                        }
                        Text(stringResource(R.string.share_intro_title), style = MaterialTheme.typography.titleMedium)
                    }
                    Spacer(Modifier.height(12.dp))
                    Text(
                        stringResource(R.string.share_intro_body),
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    if (perms.accessibility && !settings.hostViewOnly) {
                        Spacer(Modifier.height(8.dp))
                        Text(stringResource(R.string.share_control_active), style = MaterialTheme.typography.labelLarge)
                    }
                    st.stoppedReason?.let {
                        Spacer(Modifier.height(12.dp))
                        Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium)
                    }
                    Spacer(Modifier.height(12.dp))
                    val relayCount = settings.relays.count { it.share }
                    Text(
                        when {
                            targets.isEmpty() -> stringResource(R.string.share_enable_hint)
                            relayCount == 0 -> stringResource(R.string.lan_only)
                            settings.lanEnabled -> pluralStringResource(R.plurals.lan_and_relays, relayCount, relayCount)
                            else -> pluralStringResource(R.plurals.share_targets, relayCount, relayCount)
                        },
                        style = MaterialTheme.typography.labelLarge,
                        color = MaterialTheme.colorScheme.primary,
                    )
                    Spacer(Modifier.height(12.dp))
                    Button(
                        onClick = { start() },
                        enabled = targets.isNotEmpty() && requested == null && !starting,
                        modifier = Modifier.fillMaxWidth().heightIn(min = 52.dp),
                    ) {
                        Text(stringResource(R.string.share_start), style = MaterialTheme.typography.titleSmall, textAlign = TextAlign.Center)
                    }
                }
            }
        }
        Row(
            Modifier.fillMaxWidth().padding(start = 20.dp, end = 12.dp, top = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(stringResource(R.string.share_servers), Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
            TextButton(onClick = onOpenSettings) { Text(stringResource(R.string.open_settings)) }
        }
        Card(
            Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp),
            shape = RoundedCornerShape(20.dp),
            colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
        ) {
            LanSharing(settings, st, snackbar)
        }
        for (relay in settings.relays) key(relay.server) {
            Card(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp),
                shape = RoundedCornerShape(20.dp),
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
            ) {
                RelaySharing(relay, st, snackbar, app.savedSharing(relay.server))
            }
        }

        Card(
            Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = 12.dp),
            shape = RoundedCornerShape(20.dp),
            colors = CardDefaults.cardColors(
                containerColor = if (settings.hostViewOnly) MaterialTheme.colorScheme.primaryContainer
                    else MaterialTheme.colorScheme.surfaceContainer,
            ),
        ) {
            Toggle(Icons.Outlined.Visibility, stringResource(R.string.share_view_only),
                stringResource(R.string.share_view_only_hint), settings.hostViewOnly) { on ->
                app.updateSettings { it.copy(hostViewOnly = on) }
            }
        }
        SectionTitle(stringResource(R.string.permissions))
        Card(
            Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp),
            shape = RoundedCornerShape(20.dp),
            colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
        ) {
            Column(Modifier.padding(vertical = 4.dp)) {
                if (!settings.hostViewOnly) PermissionRow(
                    icon = Icons.Outlined.TouchApp,
                    title = stringResource(R.string.perm_control),
                    desc = stringResource(R.string.perm_control_desc),
                    granted = perms.accessibility,
                    action = stringResource(R.string.turn_on),
                    onAction = { showA11yGuide = true },
                )
                if (Build.VERSION.SDK_INT >= 29) {
                    PermissionRow(
                        icon = Icons.AutoMirrored.Outlined.VolumeUp,
                        title = stringResource(R.string.perm_audio),
                        desc = stringResource(R.string.perm_audio_desc),
                        granted = perms.audio,
                        action = stringResource(R.string.allow),
                        onAction = { permission.launch(Manifest.permission.RECORD_AUDIO) },
                        problem = st.audioProblem.takeIf { st.running },
                    )
                }
                if (Build.VERSION.SDK_INT >= 33) {
                    PermissionRow(
                        icon = Icons.Outlined.Notifications,
                        title = stringResource(R.string.perm_notifications),
                        desc = stringResource(R.string.perm_notifications_desc),
                        granted = perms.notifications,
                        action = stringResource(R.string.allow),
                        onAction = { permission.launch(Manifest.permission.POST_NOTIFICATIONS) },
                    )
                }
                PermissionRow(
                    icon = Icons.Outlined.BatteryAlert,
                    title = stringResource(R.string.perm_battery),
                    desc = stringResource(R.string.perm_battery_desc),
                    granted = perms.battery,
                    action = stringResource(R.string.allow),
                    onAction = { requestIgnoreBattery(ctx) },
                )
            }
        }
    }

    if (confirmStop) {
        ConfirmDialog(
            title = stringResource(R.string.share_stop_title),
            text = pluralStringResource(R.plurals.share_stop_text, st.viewers.size, st.viewers.size),
            confirm = stringResource(R.string.share_stop),
            destructive = true,
            onDismiss = { confirmStop = false },
            onConfirm = {
                confirmStop = false
                HostService.stop(ctx)
            },
        )
    }
    if (showA11yGuide) {
        AccessibilityGuide(
            title = stringResource(R.string.a11y_guide_title),
            steps = stringResource(R.string.a11y_guide_steps),
            onDismiss = { showA11yGuide = false },
        )
    }
}

/** 停止共享始终可见，不必滚过控制码、配对码和连接列表。 */
@Composable
private fun SharePage(modifier: Modifier, running: Boolean, onStop: () -> Unit, content: @Composable () -> Unit) {
    Column(modifier) {
        Row(
            Modifier.fillMaxWidth().padding(start = 20.dp, end = 16.dp, top = 12.dp, bottom = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(stringResource(R.string.share_title), style = MaterialTheme.typography.titleLarge, modifier = Modifier.weight(1f))
            if (running) {
                Button(onClick = onStop, colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error)) {
                    Text(stringResource(R.string.share_stop))
                }
            }
        }
        Column(Modifier.verticalScroll(rememberScrollState()).padding(bottom = 24.dp)) { content() }
    }
}

/**
 * 配对码：第一次连接本机的设备除了控制码还要输入它（配对之后记住那台设备，以后只要控制码）。
 * 有人多次输错时配对暂停，换一个配对码才恢复（规则在 Rust 的 airhand_link::host::pairing）
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun PairingCard(
    code: String?,
    locked: Boolean,
    paired: Int,
    onCopy: () -> Unit,
    onNewCode: () -> Unit,
    onForget: () -> Unit,
    description: Int = R.string.share_pairing_desc,
) {
    Column(Modifier.padding(start = 20.dp, end = 12.dp, top = 12.dp, bottom = 8.dp)) {
        if (code != null && !locked) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text(stringResource(R.string.share_pairing), style = MaterialTheme.typography.labelLarge)
                    Text(Code.format(code), style = MaterialTheme.typography.headlineSmall)
                }
                IconButton(onClick = onCopy) {
                    Icon(Icons.Outlined.ContentCopy, stringResource(R.string.copy))
                }
            }
            Spacer(Modifier.height(4.dp))
            Text(
                stringResource(description),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        if (locked) {
            Text(stringResource(R.string.share_pairing_locked), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
        }
        FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            TextButton(onClick = onNewCode) { Text(stringResource(R.string.share_pairing_new)) }
            if (paired > 0) {
                TextButton(onClick = onForget) {
                    Text(pluralStringResource(R.plurals.share_forget_paired, paired, paired), color = MaterialTheme.colorScheme.error)
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun SharingCard(code: String, onCopy: () -> Unit, onShare: () -> Unit, onNewCode: () -> Unit) {
    Card(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = 16.dp),
        shape = RoundedCornerShape(24.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.primaryContainer),
    ) {
        Column(Modifier.fillMaxWidth().padding(12.dp), horizontalAlignment = Alignment.CenterHorizontally) {
            Text(
                stringResource(R.string.share_your_code),
                style = MaterialTheme.typography.labelLarge,
                color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.8f),
            )
            Spacer(Modifier.height(8.dp))
            Text(
                Code.format(code),
                style = CodeStyle,
                color = MaterialTheme.colorScheme.onPrimaryContainer,
            )
            Spacer(Modifier.height(8.dp))
            FlowRow(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                FilledTonalButton(onClick = onCopy) {
                    Icon(Icons.Outlined.ContentCopy, null, Modifier.size(18.dp))
                    Spacer(Modifier.width(8.dp))
                    Text(stringResource(R.string.copy))
                }
                FilledTonalButton(onClick = onShare) {
                    Icon(Icons.Outlined.Share, null, Modifier.size(18.dp))
                    Spacer(Modifier.width(8.dp))
                    Text(stringResource(R.string.share))
                }
            }
            TextButton(onClick = onNewCode) {
                Icon(Icons.Outlined.Refresh, null, Modifier.size(18.dp))
                Spacer(Modifier.width(8.dp))
                Text(stringResource(R.string.share_new_code_button))
            }
        }
    }
}

@Composable
private fun PermissionRow(
    icon: ImageVector,
    title: String,
    desc: String,
    granted: Boolean,
    action: String,
    onAction: () -> Unit,
    problem: String? = null,
) {
    SettingRow(icon, title, desc, problem = problem) {
        if (granted) {
            Icon(Icons.Outlined.CheckCircle, stringResource(R.string.granted), tint = Brand.good, modifier = Modifier.padding(vertical = 4.dp))
        } else {
            FilledTonalButton(onClick = onAction, contentPadding = PaddingValues(horizontal = 16.dp, vertical = 8.dp)) {
                Text(action)
            }
        }
    }
}

/** 开启无障碍服务的引导（包括 Android 13 起侧载应用要先"允许受限制的设置"） */
@Composable
internal fun AccessibilityGuide(
    title: String,
    steps: String,
    onDismiss: () -> Unit,
    onOpenSettings: () -> Unit = {},
) {
    val ctx = LocalContext.current
    AlertDialog(
        onDismissRequest = onDismiss,
        icon = { Icon(Icons.Outlined.TouchApp, null) },
        title = { Text(title) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                Text(steps)
                if (Build.VERSION.SDK_INT >= 33) {
                    Spacer(Modifier.height(12.dp))
                    Text(
                        stringResource(R.string.a11y_guide_restricted),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        },
        confirmButton = {
            TextButton(onClick = {
                onDismiss()
                runCatching { ctx.startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
                    .onSuccess { onOpenSettings() }
            }) { Text(stringResource(R.string.open_settings)) }
        },
        dismissButton = {
            if (Build.VERSION.SDK_INT >= 33) {
                TextButton(onClick = {
                    onDismiss()
                    runCatching {
                        ctx.startActivity(
                            Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", ctx.packageName, null))
                                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                        )
                    }
                }) { Text(stringResource(R.string.app_info)) }
            } else {
                TextButton(onClick = onDismiss) { Text(stringResource(R.string.cancel)) }
            }
        },
    )
}

/** 各项权限的当前状态（回到前台时刷新） */
class PermissionState(private val ctx: Context) {
    var accessibility by mutableStateOf(false)
    var audio by mutableStateOf(false)
    var notifications by mutableStateOf(false)
    var battery by mutableStateOf(false)
    var version by mutableIntStateOf(0)

    fun refresh() {
        accessibility = InputService.isEnabled(ctx)
        audio = Build.VERSION.SDK_INT < 29 || granted(Manifest.permission.RECORD_AUDIO)
        notifications = Build.VERSION.SDK_INT < 33 || granted(Manifest.permission.POST_NOTIFICATIONS)
        battery = (ctx.getSystemService(Context.POWER_SERVICE) as PowerManager).isIgnoringBatteryOptimizations(ctx.packageName)
        version++
    }

    private fun granted(p: String) = ctx.checkSelfPermission(p) == PackageManager.PERMISSION_GRANTED
}

@Composable
private fun rememberPermissions(): PermissionState {
    val ctx = LocalContext.current
    val owner = LocalLifecycleOwner.current
    val state = remember { PermissionState(ctx).apply { refresh() } }
    val a11y by InputService.connected.collectAsState()
    LaunchedEffect(a11y) { state.refresh() }
    DisposableEffect(owner) {
        val obs = LifecycleEventObserver { _, e -> if (e == Lifecycle.Event.ON_RESUME) state.refresh() }
        owner.lifecycle.addObserver(obs)
        onDispose { owner.lifecycle.removeObserver(obs) }
    }
    return state
}

@SuppressLint("BatteryLife")
private fun requestIgnoreBattery(ctx: Context) {
    val i = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:${ctx.packageName}"))
    runCatching { ctx.startActivity(i) }.onFailure {
        runCatching { ctx.startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)) }
    }
}
