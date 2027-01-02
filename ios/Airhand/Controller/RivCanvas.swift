import AirhandCore
import CoreImage
import CoreVideo
import Foundation
import Metal

/// Confined to VideoDecoder.queue. Keep the lossless texture separate from
/// the latest immutable VideoToolbox picture. Full-screen video bypasses CI.
final class RivCanvas {
    private let receiver: OpaquePointer
    let width: Int
    let height: Int
    private var fields = [Int32](repeating: 0, count: 12)
    private var texture: MTLTexture?
    private var renderer: CIContext?
    private var pool: CVPixelBufferPool?
    private var overlay: CVPixelBuffer?
    var hasVideo: Bool { overlay != nil }
    private(set) var failedLayer: Codec?

    init?(_ p: VideoPacket) {
        guard let decoder = ah_riv_new() else { return nil }
        receiver = decoder
        width = p.width
        height = p.height
    }

    deinit { ah_riv_free(receiver) }

    func apply(_ p: VideoPacket, mask: UInt8, decode: (VideoPacket) -> CVPixelBuffer?) -> CVPixelBuffer? {
        failedLayer = nil
        var pixels: UnsafePointer<UInt8>?
        guard p.width == width, p.height == height, p.length > 0,
              p.data.withUnsafeBytes({ raw in
                  ah_riv_decode(receiver, raw.bindMemory(to: UInt8.self).baseAddress?.advanced(by: p.offset),
                                p.length, p.key, Int32(width), Int32(height), mask, &fields, &pixels)
              }) else { return nil }
        if let pixels {
            guard let texture = desktop() else { return nil }
            texture.replace(region: MTLRegionMake2D(Int(fields[0]), Int(fields[1]), Int(fields[2]), Int(fields[3])),
                            mipmapLevel: 0, withBytes: pixels, bytesPerRow: Int(fields[2]) * 4)
        }
        let w = Int(fields[6]), h = Int(fields[7])
        if let codec = Codec(rawValue: Int(fields[8])) {
            failedLayer = codec
            let count = Int(fields[11])
            if count != 0 {
                let start = p.data.startIndex + p.offset + Int(fields[10])
                let inner = VideoPacket(seq: p.seq, key: fields[9] != 0, codec: codec, width: w, height: h,
                                        ptsUs: p.ptsUs, data: p.data[start..<(start + count)], offset: 0, ack: {})
                overlay = decode(inner)
            }
            guard let overlay, CVPixelBufferGetWidth(overlay) == w, CVPixelBufferGetHeight(overlay) == h else { return nil }
            failedLayer = nil
            if w == width && h == height { return overlay }
        } else {
            overlay = nil
        }
        guard let texture, let renderer, let pool,
              let base = CIImage(mtlTexture: texture, options: [.colorSpace: NSNull()]) else { return nil }
        // The native dirty rectangles start at the top left. CI uses bottom left.
        var image = base.oriented(.downMirrored)
        if let overlay {
            let y = height - Int(fields[5]) - h
            image = CIImage(cvPixelBuffer: overlay)
                .transformed(by: CGAffineTransform(translationX: CGFloat(fields[4]), y: CGFloat(y)))
                .composited(over: image)
        }
        var dst: CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(nil, pool, &dst) == kCVReturnSuccess, let dst else { return nil }
        renderer.render(image, to: dst)
        return dst
    }

    private func desktop() -> MTLTexture? {
        if let texture { return texture }
        guard let device = MTLCreateSystemDefaultDevice() else { return nil }
        let desc = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .rgba8Unorm, width: width, height: height, mipmapped: false)
        desc.storageMode = .shared
        desc.usage = .shaderRead
        let attrs: [CFString: Any] = [
            kCVPixelBufferWidthKey: width, kCVPixelBufferHeightKey: height,
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA,
            kCVPixelBufferMetalCompatibilityKey: true,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as [CFString: Any],
        ]
        guard CVPixelBufferPoolCreate(nil, nil, attrs as CFDictionary, &pool) == kCVReturnSuccess else { return nil }
        renderer = CIContext(mtlDevice: device, options: [.cacheIntermediates: false, .workingColorSpace: NSNull()])
        texture = device.makeTexture(descriptor: desc)
        return texture
    }
}
