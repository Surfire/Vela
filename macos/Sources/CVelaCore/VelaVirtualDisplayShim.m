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
    // With CGVirtualDisplaySettings.hiDPI = 1, registering the logical mode (logW, logH) causes
    // WindowServer to synthesize and default directly to true 2x HiDPI (logW*2 x logH*2 pixels)
    // without a 1x native-pixel mode hijacking the default selection or blocking orientation switches.
    id mPrimary = createMode(logW, logH, hz);
    if (mPrimary) [modes addObject:mPrimary];
    if (hz > 60.0) {
        // Also register 60Hz fallback so WindowServer always accepts the mode list cleanly.
        id mFallback = createMode(logW, logH, 60.0);
        if (mFallback) [modes addObject:mFallback];
    }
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

    id desc = [[descCls alloc] init];
    [desc setValue:name forKey:@"name"];
    [desc setValue:@(maxPixels) forKey:@"maxPixelsWide"];
    [desc setValue:@(maxPixels) forKey:@"maxPixelsHigh"];
    CGSize sizeMM = CGSizeMake(155.0, 155.0);
    [desc setValue:[NSValue valueWithSize:sizeMM] forKey:@"sizeInMillimeters"];
    [desc setValue:@(0x5645) forKey:@"vendorID"];  // "VE"
    [desc setValue:@(0x4C41) forKey:@"productID"]; // "LA"
    [desc setValue:@(1) forKey:@"serialNum"];
    [desc setValue:dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0) forKey:@"queue"];

    SEL initDispSel = sel_registerName("initWithDescriptor:");
    // Transfer exact +1 ownership from alloc/initWithDescriptor: to ARC so setting
    // self.virtualDisplay = nil invokes -[CGVirtualDisplay dealloc] and removes the display cleanly.
    void *rawAllocDisp = ((void *(*)(Class, SEL))objc_msgSend)(dispCls, sel_registerName("alloc"));
    void *rawDisplay = rawAllocDisp
        ? ((void *(*)(void *, SEL, id))objc_msgSend)(rawAllocDisp, initDispSel, desc)
        : NULL;
    id display = rawDisplay ? (__bridge_transfer id)rawDisplay : nil;
    if (!display) {
        NSLog(@"[vela-vdisplay] initWithDescriptor returned nil (maxPixels=%u)", maxPixels);
        return nil;
    }

    self.virtualDisplay = display;
    NSNumber *did = [display valueForKey:@"displayID"];
    self.displayID = (CGDirectDisplayID)[did unsignedIntValue];

    uint32_t initLogW = startPortrait ? logicalShort : logicalLong;
    uint32_t initLogH = startPortrait ? logicalLong : logicalShort;

    id settings = [[setCls alloc] init];
    [settings setValue:@(s >= 2 ? 1 : 0) forKey:@"hiDPI"];
    NSArray *modes = buildTargetModes(initLogW, initLogH, (uint8_t)s, targetHz);
    [settings setValue:modes forKey:@"modes"];

    SEL applySel = sel_registerName("applySettings:");
    BOOL applied = ((BOOL (*)(id, SEL, id))objc_msgSend)(display, applySel, settings);
    if (!applied) {
        NSLog(@"[vela-vdisplay] initial applySettings returned NO (displayID=%u)", self.displayID);
        self.virtualDisplay = nil;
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
        CGError err = CGDisplaySetDisplayMode(self.displayID, best, NULL);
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
    if (!self.virtualDisplay || self.displayID == kCGNullDirectDisplay) return NO;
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
    //    Release any prior app-scoped CGDisplaySetDisplayMode override first so WindowServer
    //    accepts the updated virtual display mode list cleanly instead of freezing on the old mode.
    Class setCls = NSClassFromString(@"CGVirtualDisplaySettings");
    if (!setCls) return NO;
    if (self.hasDisplayModeOverride) {
        CGRestorePermanentDisplayConfiguration();
        self.hasDisplayModeOverride = NO;
    }
    id settings = [[setCls alloc] init];
    [settings setValue:@(s >= 2 ? 1 : 0) forKey:@"hiDPI"];
    NSArray *modes = buildTargetModes(logW, logH, (uint8_t)s, targetHz);
    [settings setValue:modes forKey:@"modes"];
    SEL applySel = sel_registerName("applySettings:");
    BOOL applied = ((BOOL (*)(id, SEL, id))objc_msgSend)(self.virtualDisplay, applySel, settings);
    if (applied) {
        self.currentRefreshRate = targetHz;
        if (![self selectDisplayModeLogicalWidth:logW logicalHeight:logH scale:(uint8_t)s refreshRate:targetHz]) {
            [self refreshCurrentModeFromDisplay];
        }
        [self applyPlacement:self.currentPlacement];
    }
    return applied;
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
    if (self.displayID != kCGNullDirectDisplay || self.hasDisplayModeOverride) {
        // Always release session-scoped display configuration (including applyPlacement
        // and CGDisplaySetDisplayMode overrides) BEFORE dropping virtualDisplay so WindowServer
        // immediately unregisters the virtual monitor without leaving ghost displays behind.
        CGRestorePermanentDisplayConfiguration();
        self.hasDisplayModeOverride = NO;
    }
    self.virtualDisplay = nil;
    self.displayID = kCGNullDirectDisplay;
}

@end
