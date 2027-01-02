package app.airhand.android.ui.phone

import android.Manifest
import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ContentPaste
import androidx.compose.material.icons.outlined.QrCodeScanner
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import app.airhand.android.R
import app.airhand.android.data.Lan
import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import kotlinx.coroutines.launch

/** 启动器留在页面上，不随 LazyColumn 里的输入框移出屏幕而注销。无需外部扫码应用。 */
@Composable
internal fun rememberLanScanner(snackbar: SnackbarHostState, onAddress: (String) -> Unit): (() -> Unit)? {
    val ctx = LocalContext.current
    if (!ctx.packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)) return null
    val scope = rememberCoroutineScope()
    fun message(id: Int) {
        scope.launch { snackbar.showSnackbar(ctx.getString(id)) }
    }
    val scan = rememberLauncherForActivityResult(ScanContract()) { result ->
        val payload = result.contents ?: return@rememberLauncherForActivityResult
        val address = Lan.scan(payload)
        if (address == null) message(R.string.lan_invalid_qr) else onAddress(address)
    }
    val camera = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (!granted) {
            message(R.string.lan_camera_denied)
        } else {
            val options = ScanOptions()
                .setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                .setPrompt(ctx.getString(R.string.lan_scan_prompt))
                .setOrientationLocked(false)
                .setBeepEnabled(false)
                .setBarcodeImageEnabled(false)
            runCatching { scan.launch(options) }.onFailure { message(R.string.lan_camera_denied) }
        }
    }
    return { camera.launch(Manifest.permission.CAMERA) }
}

@Composable
internal fun LanInput(
    value: String,
    busy: Boolean,
    isError: Boolean,
    onEdit: (String) -> Unit,
    onScan: (() -> Unit)?,
    onPaste: (() -> Unit)?,
    onSubmit: () -> Unit,
    onCancel: () -> Unit,
) {
    OutlinedTextField(
        value = value, onValueChange = onEdit,
        label = { Text(stringResource(R.string.lan_address)) },
        placeholder = { Text("192.168.1.2:4434") },
        singleLine = true, enabled = !busy, isError = isError,
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Go),
        keyboardActions = KeyboardActions(onGo = { onSubmit() }),
        trailingIcon = if (onPaste != null && !busy) ({
            IconButton(onClick = onPaste) {
                Icon(Icons.Outlined.ContentPaste, stringResource(R.string.lan_paste_address))
            }
        }) else null,
        modifier = Modifier.fillMaxWidth(),
    )
    Row(Modifier.fillMaxWidth().padding(top = 10.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        if (busy) {
            OutlinedButton(onClick = onCancel, modifier = Modifier.weight(1f)) {
                CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                Spacer(Modifier.width(8.dp))
                Text(stringResource(R.string.cancel))
            }
        } else {
            if (onScan != null) OutlinedButton(onClick = onScan, modifier = Modifier.weight(1f)) {
                Icon(Icons.Outlined.QrCodeScanner, null, Modifier.size(18.dp))
                Spacer(Modifier.width(6.dp))
                Text(stringResource(R.string.lan_scan))
            }
            Button(onClick = onSubmit, enabled = value.isNotBlank(), modifier = Modifier.weight(1f)) {
                Text(stringResource(R.string.connect))
            }
        }
    }
}

internal fun lanQrMatrix(address: String) = QRCodeWriter().encode(
    Lan.qr(address), BarcodeFormat.QR_CODE, 0, 0, mapOf(EncodeHintType.ERROR_CORRECTION to ErrorCorrectionLevel.M),
)

@Composable
internal fun LanQrDialog(address: String, onDismiss: () -> Unit) {
    val matrix = remember(address) { lanQrMatrix(address) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.lan_qr)) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                // 保留 ZXing 的四格白边；每格占整数个像素，深色模式下也不反色或插值。
                Canvas(Modifier.fillMaxWidth().aspectRatio(1f)) {
                    drawRect(Color.White)
                    val scale = (size.minDimension / matrix.width).toInt().toFloat()
                    val origin = ((size.width - matrix.width * scale) / 2).toInt().toFloat()
                    for (y in 0 until matrix.height) for (x in 0 until matrix.width) {
                        if (matrix[x, y]) drawRect(Color.Black, Offset(origin + scale * x, origin + scale * y), Size(scale, scale))
                    }
                }
                Text(address)
                Text(stringResource(R.string.lan_qr_hint))
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.close)) } },
    )
}
