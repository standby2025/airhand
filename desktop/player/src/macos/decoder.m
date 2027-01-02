// One session owner on the decode thread. Only retained, immutable NV12
// pixel buffers leave it; neither CPU mapping nor presentation happens here.
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>
#import "image.h"
#include <stdbool.h>
#include <stdlib.h>

typedef struct {
    const uint8_t *ptr;
    size_t len;
} AHParameter;

typedef struct {
    CMVideoFormatDescriptionRef format;
    VTDecompressionSessionRef session;
    uint32_t width, height;
} AHPlayerDecoder;

bool ah_player_vt_supported(CMVideoCodecType codec) {
    @autoreleasepool { return VTIsHardwareDecodeSupported(codec); }
}

void ah_player_vt_close(AHPlayerDecoder *p) {
    @autoreleasepool {
        if (p->session) {
            VTDecompressionSessionInvalidate(p->session);
            CFRelease(p->session);
        }
        if (p->format) CFRelease(p->format);
        free(p);
    }
}

static OSStatus createFormat(AHPlayerDecoder *p, CMVideoCodecType codec, const AHParameter *params) {
    const uint8_t *sets[] = {params[0].ptr, params[1].ptr, params[2].ptr};
    const size_t lengths[] = {params[0].len, params[1].len, params[2].len};
    if (codec == kCMVideoCodecType_H264 && lengths[0] && lengths[1])
        return CMVideoFormatDescriptionCreateFromH264ParameterSets(NULL, 2, sets, lengths, 4, &p->format);
    if (codec == kCMVideoCodecType_HEVC && lengths[0] && lengths[1] && lengths[2])
        return CMVideoFormatDescriptionCreateFromHEVCParameterSets(NULL, 3, sets, lengths, 4, NULL, &p->format);
    if (codec == kCMVideoCodecType_AV1 && lengths[0]) {
        NSData *record = [NSData dataWithBytes:sets[0] length:lengths[0]];
        NSDictionary *ext = @{
            (__bridge id)kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: @{@"av1C": record}
        };
        return CMVideoFormatDescriptionCreate(NULL, codec, p->width, p->height,
                                               (__bridge CFDictionaryRef)ext, &p->format);
    }
    return kVTVideoDecoderBadDataErr;
}

OSStatus ah_player_vt_create(CMVideoCodecType codec, uint32_t width, uint32_t height, bool gpu,
                             const AHParameter *params, AHPlayerDecoder **out) {
    @autoreleasepool {
        AHPlayerDecoder *p = calloc(1, sizeof(*p));
        if (!p) return kVTAllocationFailedErr;
        p->width = width;
        p->height = height;
        OSStatus result = createFormat(p, codec, params);
        if (result == noErr && !p->format) result = kVTVideoDecoderBadDataErr;
        if (result == noErr) {
            CMVideoDimensions coded = CMVideoFormatDescriptionGetDimensions(p->format);
            if (coded.width < (int32_t)width || coded.height < (int32_t)height ||
                coded.width > (int32_t)width + 64 || coded.height > (int32_t)height + 64)
                result = kVTVideoDecoderBadDataErr;
        }
        if (result == noErr) {
            NSDictionary *spec = @{
                (__bridge id)kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: @YES
            };
            // Leave the destination size unset. Padding is cropped, not scaled
            // into the picture. Both NV12 ranges can be sampled by Metal.
            NSMutableDictionary *attrs = [@{
                (__bridge id)kCVPixelBufferIOSurfacePropertiesKey: @{},
                (__bridge id)kCVPixelBufferPixelFormatTypeKey: @[
                    @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
                    @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)
                ]
            } mutableCopy];
            if (gpu) attrs[(__bridge id)kCVPixelBufferMetalCompatibilityKey] = @YES;
            result = VTDecompressionSessionCreate(NULL, p->format, (__bridge CFDictionaryRef)spec,
                                                  (__bridge CFDictionaryRef)attrs, NULL, &p->session);
            if (result == noErr && !p->session) result = kVTInvalidSessionErr;
        }
        if (result != noErr) {
            ah_player_vt_close(p);
            return result;
        }
        VTSessionSetProperty(p->session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
        *out = p;
        return noErr;
    }
}

static OSStatus describe(AHPlayerDecoder *p, CVPixelBufferRef image, AHPlayerImage *out) {
    const OSType type = CVPixelBufferGetPixelFormatType(image);
    const bool fullRange = type == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange;
    const size_t w = CVPixelBufferGetWidth(image), h = CVPixelBufferGetHeight(image);
    if ((!fullRange && type != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange) ||
        w < p->width || h < p->height || w > p->width + 64 || h > p->height + 64 ||
        CVPixelBufferGetPlaneCount(image) != 2 ||
        CVPixelBufferGetWidthOfPlane(image, 0) != w || CVPixelBufferGetHeightOfPlane(image, 0) != h ||
        CVPixelBufferGetWidthOfPlane(image, 1) != (w + 1) / 2 ||
        CVPixelBufferGetHeightOfPlane(image, 1) != (h + 1) / 2)
        return kVTVideoDecoderBadDataErr;
    uint32_t x = 0, y = 0;
    CGRect clean = CVImageBufferGetCleanRect(image);
    if (clean.size.width == p->width && clean.size.height == p->height &&
        clean.origin.x >= 0 && clean.origin.x <= w - p->width &&
        clean.origin.y >= 0 && clean.origin.y <= h - p->height) {
        x = (uint32_t)clean.origin.x;
        y = (uint32_t)clean.origin.y;
        if ((x | y) & 1 || x != clean.origin.x || y != clean.origin.y)
            return kVTVideoDecoderBadDataErr; // Airhand 4:2:0 apertures are chroma aligned.
    }
    CFTypeRef matrix;
    if (@available(macOS 12.0, *)) {
        matrix = CVBufferCopyAttachment(image, kCVImageBufferYCbCrMatrixKey, NULL);
    } else {
        matrix = CVBufferGetAttachment(image, kCVImageBufferYCbCrMatrixKey, NULL);
        if (matrix) CFRetain(matrix);
    }
    uint32_t standard = 709;
    if (matrix && CFEqual(matrix, kCVImageBufferYCbCrMatrix_ITU_R_601_4)) standard = 601;
    if (matrix && CFEqual(matrix, kCVImageBufferYCbCrMatrix_ITU_R_2020)) standard = 2020;
    if (matrix) CFRelease(matrix);
    *out = (AHPlayerImage){image, p->width, p->height, x, y, standard, fullRange};
    return noErr;
}

OSStatus ah_player_vt_decode(AHPlayerDecoder *p, const uint8_t *data, size_t len,
                             int64_t ptsUs, AHPlayerImage *out) {
    @autoreleasepool {
        CMBlockBufferRef block = NULL;
        CMSampleBufferRef sample = NULL;
        OSStatus result = CMBlockBufferCreateWithMemoryBlock(NULL, NULL, len, NULL, NULL, 0, len,
                                                              0, &block);
        if (result != noErr) return result;
        result = CMBlockBufferReplaceDataBytes(data, block, 0, len);
        CMSampleTimingInfo timing = {kCMTimeInvalid, CMTimeMake(ptsUs, 1000000), kCMTimeInvalid};
        if (result == noErr)
            result = CMSampleBufferCreateReady(NULL, block, p->format, 1, 1, &timing, 1, &len, &sample);
        CFRelease(block);
        if (result != noErr) return result;

        // Flags=0: no asynchronous callback or temporal processing. Airhand sends no B frames.
        __block CVPixelBufferRef image = NULL;
        __block OSStatus outputStatus = kVTVideoDecoderBadDataErr;
        result = VTDecompressionSessionDecodeFrameWithOutputHandler(p->session, sample, 0, NULL,
            ^(OSStatus status, VTDecodeInfoFlags flags, CVImageBufferRef buffer, CMTime time, CMTime duration) {
                (void)time;
                (void)duration;
                outputStatus = status;
                if (status == noErr && buffer && !(flags & kVTDecodeInfo_FrameDropped)) {
                    if (image) CVPixelBufferRelease(image);
                    image = CVPixelBufferRetain(buffer);
                }
            });
        CFRelease(sample);
        if (result == noErr) result = outputStatus;
        if (result == noErr) result = image ? describe(p, image, out) : kVTVideoDecoderBadDataErr;
        // Success transfers the callback's +1 to Rust, not the session.
        if (result != noErr && image) CVPixelBufferRelease(image);
        return result;
    }
}
