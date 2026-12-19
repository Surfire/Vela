#import "VelaVirtualDisplayShim.h"
#import <math.h>
#import <objc/message.h>
#import <objc/runtime.h>

@interface VelaVirtualDisplayShim ()
@property (nonatomic, strong, nullable) id virtualDisplay;
@property (nonatomic, readwrite) CGDirectDisplayID displayID;
@property (nonatomic, readwrite) uint32_t currentWidth;
@property (nonatomic, readwrite) uint32_t currentHeight;
@property (nonatomic, readwrite) uint32_t currentLogicalWidth;
@property (nonatomic, readwrite) uint32_t currentLogicalHeight;
@property (nonatomic, readwrite) uint8_t currentScale;
@property (nonatomic, readwrite) double currentRefreshRate;
@property (nonatomic, readwrite) NSInteger currentPlacement;
@property (nonatomic) BOOL hasDisplayModeOverride;
@end

@implementation VelaVirtualDisplayShim

static double normalizeRefreshRate(double refreshRate) {
    return (refreshRate >= 90.0) ? 120.0 : 60.0;
}

static BOOL doesSizeMatchOrientation(uint32_t width, uint32_t height, BOOL portrait) {
    if (width == 0 || height == 0) return NO;
    return portrait ? (height >= width) : (width >= height);
}

static id _Nullable createMode(uint32_t width, uint32_t height, double refreshRate) {
    Class modeCls = NSClassFromString(@"CGVirtualDisplayMode");
    if (!modeCls) return nil;
    SEL initSel = sel_registerName("initWithWidth:height:refreshRate:");
    if (![modeCls instancesRespondToSelector:initSel]) return nil;
    // Use raw void* + __bridge_transfer so Objective-C ARC consumes the exact +1 from alloc/init
    // without over-retaining and leaking CGVirtualDisplayMode objects.
    void *rawAlloc = ((void *(*)(Class, SEL))objc_msgSend)(modeCls, sel_registerName("alloc"));
    if (!rawAlloc) return nil;
    void *rawMode = ((void *(*)(void *, SEL, unsigned int, unsigned int, double))objc_msgSend)(
        rawAlloc, initSel, width, height, refreshRate
    );
    return rawMode ? (__bridge_transfer id)rawMode : nil;
}

static NSArray *buildTargetModes(uint32_t logW, uint32_t logH, uint8_t scale, double refreshRate) {
    NSMutableArray *modes = [NSMutableArray array];
    double hz = normalizeRefreshRate(refreshRate);
    // Register ONLY the target refresh rate mode: combining 120Hz with a 60Hz fallback alongside
    // default refreshDeadline causes macOS WindowServer + ScreenCaptureKit to clamp virtual
    // compositing to 60fps (16.67ms) even when the mode advertises 120Hz.
    id mPrimary = createMode(logW, logH, hz);
    if (mPrimary) [modes addObject:mPrimary];
    (void)scale;
    return modes;
}

- (nullable instancetype)initWithName:(NSString *)name
                          logicalLong:(uint32_t)logicalLong
                         logicalShort:(uint32_t)logicalShort
                                scale:(uint8_t)scale
                             portrait:(BOOL)startPortrait {
    return [self initWithName:name
                  logicalLong:logicalLong
                 logicalShort:logicalShort
                        scale:scale
                     portrait:startPortrait
                  refreshRate:60.0
                    placement:0];
}

- (nullable instancetype)initWithName:(NSString *)name
                          logicalLong:(uint32_t)logicalLong
                         logicalShort:(uint32_t)logicalShort
                                scale:(uint8_t)scale
                             portrait:(BOOL)startPortrait
                          refreshRate:(double)refreshRate
                            placement:(NSInteger)placement {
    self = [super init];
    if (!self) return nil;

    @autoreleasepool {
        Class descCls = NSClassFromString(@"CGVirtualDisplayDescriptor");
        Class dispCls = NSClassFromString(@"CGVirtualDisplay");
        Class setCls  = NSClassFromString(@"CGVirtualDisplaySettings");
        if (!descCls || !dispCls || !setCls) {
            return nil;
        }

        uint32_t s = (scale >= 2) ? 2 : 1;
        double targetHz = normalizeRefreshRate(refreshRate);
        // Allow up to 1920x1200 @2x (3840px) in-place upgrades if a Tablet connects during lazy cooldown.
        uint32_t requestedMax = logicalLong * s;
        uint32_t maxPixels = (requestedMax > 3840) ? requestedMax : 3840;

        uint32_t initLogW = startPortrait ? logicalShort : logicalLong;
        uint32_t initLogH = startPortrait ? logicalLong : logicalShort;
        double nominalLogicalDpi = (s >= 2) ? 110.0 : 96.0;
        double mmPerPt = 25.4 / nominalLogicalDpi;

        id desc = [[descCls alloc] init];
        [desc setValue:name forKey:@"name"];
        [desc setValue:@(maxPixels) forKey:@"maxPixelsWide"];
        [desc setValue:@(maxPixels) forKey:@"maxPixelsHigh"];
        CGSize sizeMM = CGSizeMake(
            fmax(50.0, (double)initLogW * mmPerPt),
            fmax(50.0, (double)initLogH * mmPerPt)
        );
        [desc setValue:[NSValue valueWithSize:sizeMM] forKey:@"sizeInMillimeters"];
        [desc setValue:@(0x5645) forKey:@"vendorID"];  // "VE"
        [desc setValue:@(0x4C41) forKey:@"productID"]; // "LA"
        [desc setValue:@(1) forKey:@"serialNum"];
        [desc setValue:dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0) forKey:@"queue"];

        SEL initDispSel = sel_registerName("initWithDescriptor:");
        // Transfer exact +1 ownership from alloc/initWithDescriptor: to ARC so clearing
        // _virtualDisplay invokes -[CGVirtualDisplay dealloc] synchronously on teardown.
        void *rawAllocDisp = ((void *(*)(Class, SEL))objc_msgSend)(dispCls, sel_registerName("alloc"));
        void *rawDisplay = rawAllocDisp
            ? ((void *(*)(void *, SEL, id))objc_msgSend)(rawAllocDisp, initDispSel, desc)
            : NULL;
        id display = rawDisplay ? (__bridge_transfer id)rawDisplay : nil;
        if (!display) {
            NSLog(@"[vela-vdisplay] initWithDescriptor returned nil (maxPixels=%u)", maxPixels);
            return nil;
        }

        _virtualDisplay = display;
        NSNumber *did = [_virtualDisplay valueForKey:@"displayID"];
        self.displayID = (CGDirectDisplayID)[did unsignedIntValue];

        id settings = [[setCls alloc] init];
        [settings setValue:@(s >= 2 ? 1 : 0) forKey:@"hiDPI"];
        [settings setValue:@(1.0 / targetHz) forKey:@"refreshDeadline"];
        NSArray *modes = buildTargetModes(initLogW, initLogH, (uint8_t)s, targetHz);
        [settings setValue:modes forKey:@"modes"];

        SEL applySel = sel_registerName("applySettings:");
        BOOL applied = ((BOOL (*)(id, SEL, id))objc_msgSend)(_virtualDisplay, applySel, settings);
        if (!applied) {
            NSLog(@"[vela-vdisplay] initial applySettings returned NO (displayID=%u)", self.displayID);
            _virtualDisplay = nil;
            return nil;
        }

        self.currentWidth = initLogW * s;
        self.currentHeight = initLogH * s;
        self.currentLogicalWidth = initLogW;
        self.currentLogicalHeight = initLogH;
        self.currentScale = (uint8_t)s;
        self.currentRefreshRate = targetHz;
        self.currentPlacement = placement;

        // Select exact starting HiDPI mode (retrying briefly if WindowServer is still synthesizing
        // the 2x HiDPI mode list right after lock-screen unlock) and apply placement.
        BOOL modeLocked = [self selectDisplayModeLogicalWidth:initLogW logicalHeight:initLogH scale:(uint8_t)s refreshRate:targetHz];
        for (int attempt = 0; !modeLocked && attempt < 4; attempt++) {
            usleep(40000); // 40ms bounded wait for WindowServer HiDPI mode publication
            modeLocked = [self selectDisplayModeLogicalWidth:initLogW logicalHeight:initLogH scale:(uint8_t)s refreshRate:targetHz];
        }
        if (!modeLocked) {
            [self refreshCurrentModeFromDisplay];
        }
        [self applyPlacement:placement];
    }
    return self;
}

- (void)refreshCurrentModeFromDisplay {
    if (self.displayID == kCGNullDirectDisplay) return;
    CGDisplayModeRef cur = CGDisplayCopyDisplayMode(self.displayID);
    if (!cur) return;
    size_t mw = CGDisplayModeGetWidth(cur);
    size_t mh = CGDisplayModeGetHeight(cur);
    size_t pw = CGDisplayModeGetPixelWidth(cur);
    size_t ph = CGDisplayModeGetPixelHeight(cur);
    double hz = CGDisplayModeGetRefreshRate(cur);
    if (pw > 0 && ph > 0) {
        self.currentWidth = (uint32_t)pw;
        self.currentHeight = (uint32_t)ph;
        self.currentLogicalWidth = (uint32_t)mw;
        self.currentLogicalHeight = (uint32_t)mh;
        self.currentScale = (mw > 0 && pw > mw) ? 2 : 1;
        if (hz > 0.0) {
            self.currentRefreshRate = hz;
        }
    }
    CGDisplayModeRelease(cur);
}

- (BOOL)selectDisplayModeLogicalWidth:(uint32_t)logW logicalHeight:(uint32_t)logH scale:(uint8_t)scale refreshRate:(double)refreshRate {
    @autoreleasepool {
        if (self.displayID == kCGNullDirectDisplay) return NO;
        uint32_t targetScale = (scale >= 2) ? 2 : 1;
        uint32_t targetPixW = logW * targetScale;
        uint32_t targetPixH = logH * targetScale;
        double targetHz = normalizeRefreshRate(refreshRate);

        // Fast path: if WindowServer already selected the exact target HiDPI mode after applySettings:,
        // avoid creating an unnecessary CGDisplaySetDisplayMode override.
        CGDisplayModeRef cur = CGDisplayCopyDisplayMode(self.displayID);
        if (cur) {
            size_t cmw = CGDisplayModeGetWidth(cur);
            size_t cmh = CGDisplayModeGetHeight(cur);
            size_t cpw = CGDisplayModeGetPixelWidth(cur);
            size_t cph = CGDisplayModeGetPixelHeight(cur);
            double chz = CGDisplayModeGetRefreshRate(cur);
            CGDisplayModeRelease(cur);
            BOOL hzOk = (chz <= 0.0) || (fabs(chz - targetHz) < 1.5);
            if (cmw == logW && cmh == logH && cpw == targetPixW && cph == targetPixH && hzOk) {
                self.currentWidth = (uint32_t)cpw;
                self.currentHeight = (uint32_t)cph;
                self.currentLogicalWidth = (uint32_t)cmw;
                self.currentLogicalHeight = (uint32_t)cmh;
                self.currentScale = (cmw > 0 && cpw > cmw) ? 2 : 1;
                self.currentRefreshRate = (chz > 0.0) ? chz : targetHz;
                return YES;
            }
        }

        NSDictionary *opts = @{ (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES };
        CFArrayRef allModes = CGDisplayCopyAllDisplayModes(self.displayID, (__bridge CFDictionaryRef)opts);
        if (!allModes) return NO;

        CGDisplayModeRef exactHzMatch = NULL;
        CGDisplayModeRef exactMatch = NULL;
        CGDisplayModeRef logicalFallback = NULL;

        CFIndex count = CFArrayGetCount(allModes);
        for (CFIndex i = 0; i < count; i++) {
            CGDisplayModeRef m = (CGDisplayModeRef)CFArrayGetValueAtIndex(allModes, i);
            size_t mw = CGDisplayModeGetWidth(m);
            size_t mh = CGDisplayModeGetHeight(m);
            size_t pw = CGDisplayModeGetPixelWidth(m);
            size_t ph = CGDisplayModeGetPixelHeight(m);
            double mhz = CGDisplayModeGetRefreshRate(m);
            if (mw == logW && mh == logH && pw == targetPixW && ph == targetPixH) {
                if (!exactMatch) {
                    exactMatch = m;
                }
                if (mhz > 0.0 && fabs(mhz - targetHz) < 1.5) {
                    exactHzMatch = m;
                    break;
                }
            }
            if (!logicalFallback && targetScale == 1 && mw == logW && mh == logH) {
                logicalFallback = m;
            }
        }

        CGDisplayModeRef best = exactHzMatch ? exactHzMatch : (exactMatch ? exactMatch : logicalFallback);
        BOOL ok = NO;
        if (best) {
            CGDisplayConfigRef cfg = NULL;
            CGError err = CGBeginDisplayConfiguration(&cfg);
            if (err == kCGErrorSuccess && cfg != NULL) {
                CGConfigureDisplayWithDisplayMode(cfg, self.displayID, best, NULL);
                err = CGCompleteDisplayConfiguration(cfg, kCGConfigureForSession);
            }
            if (err == kCGErrorSuccess) {
                self.hasDisplayModeOverride = YES;
                size_t bw = CGDisplayModeGetWidth(best);
                size_t bh = CGDisplayModeGetHeight(best);
                size_t bpw = CGDisplayModeGetPixelWidth(best);
                size_t bph = CGDisplayModeGetPixelHeight(best);
                double bhz = CGDisplayModeGetRefreshRate(best);
                self.currentWidth = (uint32_t)bpw;
                self.currentHeight = (uint32_t)bph;
                self.currentLogicalWidth = (uint32_t)bw;
                self.currentLogicalHeight = (uint32_t)bh;
                self.currentScale = (bw > 0 && bpw > bw) ? 2 : 1;
                self.currentRefreshRate = (bhz > 0.0) ? bhz : targetHz;
                ok = YES;
            }
        }
        CFRelease(allModes);
        return ok;
    }
}

- (BOOL)applyOrientationPortrait:(BOOL)portrait
                     logicalLong:(uint32_t)logicalLong
                    logicalShort:(uint32_t)logicalShort
                           scale:(uint8_t)scale {
    return [self applyOrientationPortrait:portrait
                              logicalLong:logicalLong
                             logicalShort:logicalShort
                                    scale:scale
                              refreshRate:self.currentRefreshRate > 0.0 ? self.currentRefreshRate : 60.0];
}

- (BOOL)applyOrientationPortrait:(BOOL)portrait
                     logicalLong:(uint32_t)logicalLong
                    logicalShort:(uint32_t)logicalShort
                           scale:(uint8_t)scale
                     refreshRate:(double)refreshRate {
    @autoreleasepool {
        if (!_virtualDisplay || self.displayID == kCGNullDirectDisplay) return NO;
        uint32_t s = (scale >= 2) ? 2 : 1;
        uint32_t logW = portrait ? logicalShort : logicalLong;
        uint32_t logH = portrait ? logicalLong : logicalShort;
        double targetHz = normalizeRefreshRate(refreshRate);
        BOOL hzChanged = fabs(self.currentRefreshRate - targetHz) >= 1.5;

        // 1. Try instant native CoreGraphics mode switch if the exact target HiDPI mode & refresh rate
        //    is already exposed by WindowServer.
        if (!hzChanged && [self selectDisplayModeLogicalWidth:logW logicalHeight:logH scale:(uint8_t)s refreshRate:targetHz]) {
            [self applyPlacement:self.currentPlacement];
            return YES;
        }

        // 2. Fallback: update CGVirtualDisplaySettings in-place on the SAME displayID.
        //    Access _virtualDisplay directly inside @autoreleasepool so ARC never places a retained
        //    CGVirtualDisplay reference into an undrained caller autorelease pool.
        //    Never invoke process-wide CGRestorePermanentDisplayConfiguration(), which would wipe out
        //    user display overrides on physical monitors.
        Class setCls = NSClassFromString(@"CGVirtualDisplaySettings");
        if (!setCls) return NO;
        self.hasDisplayModeOverride = NO;
        id settings = [[setCls alloc] init];
        [settings setValue:@(s >= 2 ? 1 : 0) forKey:@"hiDPI"];
        [settings setValue:@(1.0 / targetHz) forKey:@"refreshDeadline"];
        NSArray *modes = buildTargetModes(logW, logH, (uint8_t)s, targetHz);
        [settings setValue:modes forKey:@"modes"];
        SEL applySel = sel_registerName("applySettings:");
        BOOL applied = ((BOOL (*)(id, SEL, id))objc_msgSend)(_virtualDisplay, applySel, settings);
        if (!applied) {
            return NO;
        }
        // Wait boundedly for macOS WindowServer to asynchronously publish the new
        // portrait/landscape HiDPI mode (matching initWithName:). Never return YES
        // while CGDisplayCopyDisplayMode still reports stale opposite-orientation dimensions.
        BOOL modeLocked = [self selectDisplayModeLogicalWidth:logW logicalHeight:logH scale:(uint8_t)s refreshRate:targetHz];
        for (int attempt = 0; !modeLocked && attempt < 6; attempt++) {
            usleep(40000); // 40ms bounded wait (up to 240ms total) for WindowServer mode publication
            modeLocked = [self selectDisplayModeLogicalWidth:logW logicalHeight:logH scale:(uint8_t)s refreshRate:targetHz];
        }
        if (!modeLocked) {
            [self refreshCurrentModeFromDisplay];
        }
        BOOL orientationSettled = doesSizeMatchOrientation(self.currentWidth, self.currentHeight, portrait);
        if (!orientationSettled) {
            NSLog(@"[vela-vdisplay] applyOrientationPortrait(%d) did not settle to %ux%u (live=%ux%u, displayID=%u)",
                  portrait ? 1 : 0, logW * s, logH * s, self.currentWidth, self.currentHeight, self.displayID);
            return NO;
        }
        if (self.currentRefreshRate <= 0.0) {
            self.currentRefreshRate = targetHz;
        }
        [self applyPlacement:self.currentPlacement];
        return YES;
    }
}

- (BOOL)applyPlacement:(NSInteger)placement {
    if (self.displayID == kCGNullDirectDisplay) return NO;
    self.currentPlacement = placement;

    CGDirectDisplayID mainID = CGMainDisplayID();
    CGRect mainBounds = CGDisplayBounds(mainID);
    int32_t originX = 0;
    int32_t originY = 0;

    switch (placement) {
        case 1: // right (flush right edge of main display)
            originX = (int32_t)CGRectGetMaxX(mainBounds);
            originY = (int32_t)CGRectGetMinY(mainBounds);
            break;
        case 2: // left (flush left edge of main display)
            originX = (int32_t)CGRectGetMinX(mainBounds) - (int32_t)self.currentLogicalWidth;
            originY = (int32_t)CGRectGetMinY(mainBounds);
            break;
        default: // 0: corner (1px diagonal touch; existing safe phone behavior)
            originX = (int32_t)CGRectGetMaxX(mainBounds) - 1;
            originY = (int32_t)CGRectGetMaxY(mainBounds) - 1;
            break;
    }

    CGDisplayConfigRef cfg = NULL;
    if (CGBeginDisplayConfiguration(&cfg) != kCGErrorSuccess) return NO;
    CGConfigureDisplayOrigin(cfg, self.displayID, originX, originY);
    CGError err = CGCompleteDisplayConfiguration(cfg, kCGConfigureForSession);
    return err == kCGErrorSuccess;
}

- (BOOL)pinToMainDisplayCorner {
    return [self applyPlacement:0];
}

- (void)teardown {
    // Release ONLY our CGVirtualDisplay instance synchronously inside @autoreleasepool
    // (never call process-wide CGRestorePermanentDisplayConfiguration(), which resets physical monitors).
    @autoreleasepool {
        self.hasDisplayModeOverride = NO;
        _virtualDisplay = nil;
        self.displayID = kCGNullDirectDisplay;
    }
}

- (void)dealloc {
    [self teardown];
}

@end
