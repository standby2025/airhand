// Main-thread GameController polling; no background monitoring, handler
// replacement, controller discovery prompts or system-wide input hooks.
#import <AppKit/AppKit.h>
#import <CoreHaptics/CoreHaptics.h>
#import <GameController/GameController.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>

typedef struct {
    uint16_t buttons;
    uint8_t lt, rt;
    int16_t lx, ly, rx, ry;
} AHPad;
_Static_assert(sizeof(AHPad) == 12, "Pad wire adapter layout");

static int16_t axis(float value) {
    return (int16_t)lrintf(fmaxf(-1, fminf(1, value)) * (value < 0 ? 32768 : 32767));
}

static uint8_t trigger(float value) {
    return (uint8_t)lrintf(fmaxf(0, fminf(1, value)) * 255);
}

static AHPad snapshot(GCExtendedGamepad *g) {
    // XInput positions, including the optional controls (nil reads as zero).
    uint16_t buttons = 0;
    if (g.dpad.up.isPressed) buttons |= 0x0001;
    if (g.dpad.down.isPressed) buttons |= 0x0002;
    if (g.dpad.left.isPressed) buttons |= 0x0004;
    if (g.dpad.right.isPressed) buttons |= 0x0008;
    if (g.buttonMenu.isPressed) buttons |= 0x0010;
    if (g.buttonOptions.isPressed) buttons |= 0x0020;
    if (g.leftThumbstickButton.isPressed) buttons |= 0x0040;
    if (g.rightThumbstickButton.isPressed) buttons |= 0x0080;
    if (g.leftShoulder.isPressed) buttons |= 0x0100;
    if (g.rightShoulder.isPressed) buttons |= 0x0200;
    if (g.buttonHome.isPressed) buttons |= 0x0400;
    if (g.buttonA.isPressed) buttons |= 0x1000;
    if (g.buttonB.isPressed) buttons |= 0x2000;
    if (g.buttonX.isPressed) buttons |= 0x4000;
    if (g.buttonY.isPressed) buttons |= 0x8000;
    return (AHPad){buttons, trigger(g.leftTrigger.value), trigger(g.rightTrigger.value),
                   axis(g.leftThumbstick.xAxis.value), axis(g.leftThumbstick.yAxis.value),
                   axis(g.rightThumbstick.xAxis.value), axis(g.rightThumbstick.yAxis.value)};
}

@interface AHMotor : NSObject
- (instancetype)initWithEngine:(CHHapticEngine *)engine sharpness:(float)sharpness;
- (void)play:(uint8_t)level;
@end

@implementation AHMotor {
    CHHapticEngine *_engine;
    id<CHHapticPatternPlayer> _player;
    float _sharpness;
    NSTimeInterval _refresh;
}
- (instancetype)initWithEngine:(CHHapticEngine *)engine sharpness:(float)sharpness {
    if (!engine) return nil;
    if ((self = [super init])) {
        _engine = engine;
        _sharpness = sharpness;
    }
    return self;
}
- (void)play:(uint8_t)level {
    // Bound effect lifetime independently of the foreground poll. Reuse the
    // player for rapid intensity updates; refresh before its one second ends.
    NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
    CHHapticDynamicParameter *intensity = [[CHHapticDynamicParameter alloc]
        initWithParameterID:CHHapticDynamicParameterIDHapticIntensityControl
        value:level / 255.f relativeTime:0];
    if (level && now < _refresh &&
        [_player sendParameters:@[intensity] atTime:CHHapticTimeImmediate error:nil]) return;
    [_player stopAtTime:CHHapticTimeImmediate error:nil];
    _player = nil;
    if (!level || ![_engine startAndReturnError:nil]) return;
    CHHapticEvent *event = [[CHHapticEvent alloc]
        initWithEventType:CHHapticEventTypeHapticContinuous
        parameters:@[
            [[CHHapticEventParameter alloc] initWithParameterID:CHHapticEventParameterIDHapticIntensity value:1],
            [[CHHapticEventParameter alloc] initWithParameterID:CHHapticEventParameterIDHapticSharpness value:_sharpness]
        ] relativeTime:0 duration:1];
    CHHapticPattern *pattern = [[CHHapticPattern alloc] initWithEvents:@[event]
        parameters:@[intensity] error:nil];
    if (!pattern) return;
    _player = [_engine createPlayerWithPattern:pattern error:nil];
    if (![_player startAtTime:CHHapticTimeImmediate error:nil]) _player = nil;
    _refresh = now + 0.45;
}
- (void)dealloc {
    [_player stopAtTime:CHHapticTimeImmediate error:nil];
    [_engine stopWithCompletionHandler:nil];
}
@end

@interface AHController : NSObject
@property(nonatomic, strong) GCController *device;
- (void)rumble:(uint8_t)large small:(uint8_t)small;
@end

@implementation AHController {
    AHMotor *_left, *_right;
}
- (void)rumble:(uint8_t)large small:(uint8_t)small {
    GCDeviceHaptics *h = self.device.haptics;
    if (!h) return;
    if (!_left && !_right && (large || small)) {
        if ([h.supportedLocalities containsObject:GCHapticsLocalityLeftHandle] &&
            [h.supportedLocalities containsObject:GCHapticsLocalityRightHandle]) {
            _left = [[AHMotor alloc] initWithEngine:[h createEngineWithLocality:GCHapticsLocalityLeftHandle] sharpness:0.2];
            _right = [[AHMotor alloc] initWithEngine:[h createEngineWithLocality:GCHapticsLocalityRightHandle] sharpness:0.8];
        }
        if (!_left || !_right) {
            _right = nil;
            _left = [[AHMotor alloc] initWithEngine:[h createEngineWithLocality:GCHapticsLocalityDefault] sharpness:0.5];
        }
    }
    [_left play:_right ? large : MAX(large, small)];
    [_right play:small];
}
@end

@interface AHPads : NSObject {
@public
    __weak NSWindow *window;
    AHController *slots[4];
}
@end
@implementation AHPads
@end

static bool foreground(NSWindow *window) {
    return NSThread.isMainThread && NSApp.isActive && window.isKeyWindow &&
           window.isVisible && !window.isMiniaturized;
}

void *ah_pads_open(void *view) {
    if (!NSThread.isMainThread) return NULL;
    NSWindow *window = [(__bridge NSView *)view window];
    if (!foreground(window)) return NULL;
    AHPads *pads = [AHPads new];
    pads->window = window;
    return (__bridge_retained void *)pads;
}

int32_t ah_pads_read(void *ptr, AHPad *states) {
    AHPads *pads = (__bridge AHPads *)ptr;
    if (!foreground(pads->window)) return -1;
    @autoreleasepool {
        NSArray<GCController *> *devices = GCController.controllers;
        // Keep existing slots independent of framework enumeration order.
        // Don't reuse a detached slot until the next (post-removal) poll.
        for (GCController *device in devices) {
            if (!device.extendedGamepad) continue;
            int slot = -1;
            for (int i = 0; i < 4; i++) {
                if (pads->slots[i].device == device) { slot = -1; break; }
                if (slot < 0 && !pads->slots[i]) slot = i;
            }
            if (slot >= 0) {
                pads->slots[slot] = [AHController new];
                pads->slots[slot].device = device;
            }
        }
        int32_t mask = 0;
        for (int i = 0; i < 4; i++) {
            GCController *device = pads->slots[i].device;
            if (!device.extendedGamepad || [devices indexOfObjectIdenticalTo:device] == NSNotFound) {
                pads->slots[i] = nil;
                continue;
            }
            states[i] = snapshot(device.extendedGamepad);
            mask |= 1 << i;
        }
        return mask;
    }
}

void ah_pads_rumble(void *ptr, uint8_t i, uint8_t large, uint8_t small) {
    AHPads *pads = (__bridge AHPads *)ptr;
    if (i < 4 && foreground(pads->window)) [pads->slots[i] rumble:large small:small];
}

void ah_pads_close(void *ptr) {
    (void)CFBridgingRelease(ptr);
}
