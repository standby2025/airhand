#pragma once

#import <CoreVideo/CoreVideo.h>

// Layout shared with GpuFrame in image.rs. One +1 CVPixelBuffer reference and
// its validated visible rectangle, in luma pixels (not texture coordinates).
typedef struct {
    CVPixelBufferRef buffer;
    uint32_t width, height, x, y;
    uint32_t matrix; // 601, 709 or 2020
    uint32_t fullRange;
} AHPlayerImage;
