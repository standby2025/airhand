import AVFoundation
import CoreImage
import CoreImage.CIFilterBuiltins
import SwiftUI

struct LANPermissionNote: View {
    var body: some View {
        Label(L.t("lan_permission"), systemImage: "exclamationmark.triangle.fill")
            .font(.footnote).foregroundStyle(Theme.warn)
        OpenPermissionSettings()
    }
}

private struct OpenPermissionSettings: View {
    @Environment(\.openURL) private var openURL

    var body: some View {
        Button(L.t("open_settings")) {
            if let url = URL(string: UIApplication.openSettingsURLString) { openURL(url) }
        }
        .buttonStyle(SecondaryButtonStyle(tint: Theme.c3))
    }
}

/// 只接收已验证的地址，不把配对码、设备密钥等传给二维码生成器。
struct LANQRCode: View {
    let endpoint: LANEndpoint
    @State private var image: CGImage?
    private static let context = CIContext()

    static func makeImage(_ endpoint: LANEndpoint) -> CGImage? {
        let qr = CIFilter.qrCodeGenerator()
        qr.message = Data(endpoint.qrPayload.utf8)
        qr.correctionLevel = "M"
        guard let output = qr.outputImage else { return nil }
        return context.createCGImage(output, from: output.extent)
    }

    var body: some View {
        ZStack {
            if let image {
                Image(decorative: image, scale: 1)
                    .resizable().interpolation(.none).scaledToFit()
                    .frame(maxWidth: 190)
                    .padding(28).background(.white, in: RoundedRectangle(cornerRadius: 16))
                    .accessibilityElement().accessibilityLabel(L.t("lan_qr_label", endpoint.address))
            }
        }
        .task(id: endpoint.address) { image = Self.makeImage(endpoint) }
    }
}

struct LANScanner: View {
    let accept: (LANEndpoint) -> Void
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var phase
    @State private var authorization = AVCaptureDevice.authorizationStatus(for: .video)
    @State private var unavailable = false
    @State private var invalid = false

    var body: some View {
        NavigationStack {
            VStack(spacing: 16) {
                if unavailable {
                    Label(L.t("lan_camera_unavailable"), systemImage: "camera.fill")
                } else if authorization == .denied || authorization == .restricted {
                    Label(L.t("lan_camera_permission"), systemImage: "camera.fill")
                    OpenPermissionSettings()
                } else if authorization == .authorized, phase == .active {
                    QRPreview(unavailable: { unavailable = true }) { value in
                        guard let endpoint = LANEndpoint.scanned(value) else { invalid = true; return false }
                        accept(endpoint)
                        dismiss()
                        return true
                    }
                    .clipShape(RoundedRectangle(cornerRadius: 20))
                    Text(L.t(invalid ? "lan_qr_invalid" : "lan_scan_hint"))
                        .font(.subheadline).foregroundStyle(invalid ? Theme.warn : Theme.sub)
                } else {
                    ProgressView()
                }
            }
            .padding(20).frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Theme.bg.ignoresSafeArea())
            .navigationTitle(L.t("lan_scan")).navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button(L.t("cancel")) { dismiss() } } }
        }
        .task(id: phase) {
            guard phase == .active else { return }
            if AVCaptureDevice.authorizationStatus(for: .video) == .notDetermined {
                _ = await AVCaptureDevice.requestAccess(for: .video)
            }
            if !Task.isCancelled { authorization = AVCaptureDevice.authorizationStatus(for: .video) }
        }
    }
}

/// 退出前台会从视图树移除，按顺序停止相机。AVFoundation 的阻塞配置和启停都不占用主线程。
private struct QRPreview: UIViewRepresentable {
    let unavailable: () -> Void
    let read: (String) -> Bool

    final class Preview: UIView {
        override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
        var preview: AVCaptureVideoPreviewLayer { layer as! AVCaptureVideoPreviewLayer }
        private var rotation: AVCaptureDevice.RotationCoordinator?
        private var observation: NSKeyValueObservation?

        func follow(_ camera: AVCaptureDevice) {
            let coordinator = AVCaptureDevice.RotationCoordinator(device: camera, previewLayer: preview)
            rotation = coordinator
            observation = coordinator.observe(\.videoRotationAngleForHorizonLevelPreview, options: [.initial, .new]) {
                [weak self] current, _ in
                let angle = current.videoRotationAngleForHorizonLevelPreview
                DispatchQueue.main.async {
                    guard let connection = self?.preview.connection, connection.isVideoRotationAngleSupported(angle) else { return }
                    connection.videoRotationAngle = angle
                }
            }
        }
    }

    final class Coordinator: NSObject, AVCaptureMetadataOutputObjectsDelegate {
        private static let queue = DispatchQueue(label: "airhand.camera.qr", qos: .userInitiated)
        let session = AVCaptureSession()
        let read: (String) -> Bool
        var finished = false

        init(read: @escaping (String) -> Bool) { self.read = read }

        func start(in view: Preview, unavailable: @escaping () -> Void) {
            Self.queue.async { [self, weak view] in
                let output = AVCaptureMetadataOutput()
                session.automaticallyConfiguresApplicationAudioSession = false
                guard let camera = AVCaptureDevice.default(for: .video),
                      let input = try? AVCaptureDeviceInput(device: camera), session.canAddInput(input) else {
                    DispatchQueue.main.async { if !self.finished { unavailable() } }
                    return
                }
                session.addInput(input)
                if session.canSetSessionPreset(.hd1280x720) { session.sessionPreset = .hd1280x720 }
                guard session.canAddOutput(output) else {
                    DispatchQueue.main.async { if !self.finished { unavailable() } }
                    return
                }
                session.addOutput(output)
                guard output.availableMetadataObjectTypes.contains(.qr) else {
                    DispatchQueue.main.async { if !self.finished { unavailable() } }
                    return
                }
                output.setMetadataObjectsDelegate(self, queue: .main)
                output.metadataObjectTypes = [.qr]
                session.startRunning()
                let running = session.isRunning
                DispatchQueue.main.async {
                    guard !self.finished else { return }
                    if running { view?.follow(camera) } else { unavailable() }
                }
            }
        }

        func stop() {
            finished = true
            Self.queue.async { [session] in
                session.stopRunning()
                for case let output as AVCaptureMetadataOutput in session.outputs {
                    output.setMetadataObjectsDelegate(nil, queue: nil)
                }
            }
        }

        func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput metadataObjects: [AVMetadataObject],
                            from connection: AVCaptureConnection) {
            for case let item as AVMetadataMachineReadableCodeObject in metadataObjects {
                guard !finished else { return }
                if let value = item.stringValue { finished = read(value) }
            }
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(read: read) }

    func makeUIView(context: Context) -> Preview {
        let view = Preview()
        view.preview.videoGravity = .resizeAspectFill
        view.preview.session = context.coordinator.session
        context.coordinator.start(in: view, unavailable: unavailable)
        return view
    }

    func updateUIView(_ uiView: Preview, context: Context) {}

    static func dismantleUIView(_ uiView: Preview, coordinator: Coordinator) { coordinator.stop() }
}
