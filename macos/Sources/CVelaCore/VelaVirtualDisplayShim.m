#import "VelaVirtualDisplayShim.h"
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
@property (nonatomic) BOOL hasDisplayModeOverride;
@end

@implementation VelaVirtualDisplayShim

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

static NSArray *buildTargetModes(uint32_t logW, uint32_t logH, uint8_t scale) {
    NSMutableArray *modes = [NSMutableArray array];
    // With CGVirtualDisplaySettings.hiDPI = 1, registering the logical mode (logW, logH) causes
    // WindowServer to synthesize and default directly to true 2x HiDPI (logW*2 x logH*2 pixels)
    // without a 1x native-pixel mode hijacking the default selection or blocking orientation switches.
    id mLog = createMode(logW, logH, 60.0);
    if (mLog) [modes addObject:mLog];
    (void)scale;
    return modes;
}

- (nullable instancetype)initWithName:(NSString *)name
                          logicalLong:(uint32_t)logicalLong
                         logicalShort:(uint32_t)logicalShort
                                scale:(uint8_t)scale
                             portrait:(BOOL)startPortrait {
    self = [super init];
    if (!self) return nil;

    Class descCls = NSClassFromString(@"CGVirtualDisplayDescriptor");
    Class dispCls = NSClassFromString(@"CGVirtualDisplay");
    Class setCls  = NSClassFromString(@"CGVirtualDisplaySettings");
    if (!descCls || !dispCls || !setCls) {
        return nil;
    }

    uint32_t s = (scale >= 2) ? 2 : 1;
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
    NSArray *modes = buildTargetModes(initLogW, initLogH, (uint8_t)s);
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

    // Select exact starting HiDPI mode (retrying briefly if WindowServer is still synthesizing
    // the 2x HiDPI mode list right after lock-screen unlock) and corner-pin to main display.
    BOOL modeLocked = [self selectDisplayModeLogicalWidth:initLogW logicalHeight:initLogH scale:(uint8_t)s];
    for (int attempt = 0; !modeLocked && attempt < 4; attempt++) {
        usleep(40000); // 40ms bounded wait for WindowServer HiDPI mode publication
        modeLocked = [self selectDisplayModeLogicalWidth:initLogW logicalHeight:initLogH scale:(uint8_t)s];
    }
    if (!modeLocked) {
        [self refreshCurrentModeFromDisplay];
    }
    [self pinToMainDisplayCorner];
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
    if (pw > 0 && ph > 0) {
        self.currentWidth = (uint32_t)pw;
        self.currentHeight = (uint32_t)ph;
        self.currentLogicalWidth = (uint32_t)mw;
        self.currentLogicalHeight = (uint32_t)mh;
        self.currentScale = (mw > 0 && pw > mw) ? 2 : 1;
    }
    CGDisplayModeRelease(cur);
}

- (BOOL)selectDisplayModeLogicalWidth:(uint32_t)logW logicalHeight:(uint32_t)logH scale:(uint8_t)scale {
    if (self.displayID == kCGNullDirectDisplay) return NO;
    uint32_t targetScale = (scale >= 2) ? 2 : 1;
    uint32_t targetPixW = logW * targetScale;
    uint32_t targetPixH = logH * targetScale;

    // Fast path: if WindowServer already selected the exact target HiDPI mode after applySettings:,
    // avoid creating an unnecessary CGDisplaySetDisplayMode override.
    CGDisplayModeRef cur = CGDisplayCopyDisplayMode(self.displayID);
    if (cur) {
        size_t cmw = CGDisplayModeGetWidth(cur);
        size_t cmh = CGDisplayModeGetHeight(cur);
        size_t cpw = CGDisplayModeGetPixelWidth(cur);
        size_t cph = CGDisplayModeGetPixelHeight(cur);
        CGDisplayModeRelease(cur);
        if (cmw == logW && cmh == logH && cpw == targetPixW && cph == targetPixH) {
            self.currentWidth = (uint32_t)cpw;
            self.currentHeight = (uint32_t)cph;
            self.currentLogicalWidth = (uint32_t)cmw;
            self.currentLogicalHeight = (uint32_t)cmh;
            self.currentScale = (cmw > 0 && cpw > cmw) ? 2 : 1;
            return YES;
        }
    }

    NSDictionary *opts = @{ (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES };
    CFArrayRef allModes = CGDisplayCopyAllDisplayModes(self.displayID, (__bridge CFDictionaryRef)opts);
    if (!allModes) return NO;

    CGDisplayModeRef exactMatch = NULL;
    CGDisplayModeRef logicalFallback = NULL;

    CFIndex count = CFArrayGetCount(allModes);
    for (CFIndex i = 0; i < count; i++) {
        CGDisplayModeRef m = (CGDisplayModeRef)CFArrayGetValueAtIndex(allModes, i);
        size_t mw = CGDisplayModeGetWidth(m);
        size_t mh = CGDisplayModeGetHeight(m);
        size_t pw = CGDisplayModeGetPixelWidth(m);
        size_t ph = CGDisplayModeGetPixelHeight(m);
        if (mw == logW && mh == logH && pw == targetPixW && ph == targetPixH) {
            exactMatch = m;
            break;
        }
        if (!logicalFallback && targetScale == 1 && mw == logW && mh == logH) {
            logicalFallback = m;
        }
    }

    CGDisplayModeRef best = exactMatch ? exactMatch : logicalFallback;
    BOOL ok = NO;
    if (best) {
        CGError err = CGDisplaySetDisplayMode(self.displayID, best, NULL);
        if (err == kCGErrorSuccess) {
            self.hasDisplayModeOverride = YES;
            size_t bw = CGDisplayModeGetWidth(best);
            size_t bh = CGDisplayModeGetHeight(best);
            size_t bpw = CGDisplayModeGetPixelWidth(best);
            size_t bph = CGDisplayModeGetPixelHeight(best);
            self.currentWidth = (uint32_t)bpw;
            self.currentHeight = (uint32_t)bph;
            self.currentLogicalWidth = (uint32_t)bw;
            self.currentLogicalHeight = (uint32_t)bh;
            self.currentScale = (bw > 0 && bpw > bw) ? 2 : 1;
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
    if (!self.virtualDisplay || self.displayID == kCGNullDirectDisplay) return NO;
    uint32_t s = (scale >= 2) ? 2 : 1;
    uint32_t logW = portrait ? logicalShort : logicalLong;
    uint32_t logH = portrait ? logicalLong : logicalShort;

    // 1. Try instant native CoreGraphics mode switch if the exact target HiDPI mode is already exposed.
    if ([self selectDisplayModeLogicalWidth:logW logicalHeight:logH scale:(uint8_t)s]) {
        [self pinToMainDisplayCorner];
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
    NSArray *modes = buildTargetModes(logW, logH, (uint8_t)s);
    [settings setValue:modes forKey:@"modes"];
    SEL applySel = sel_registerName("applySettings:");
    BOOL applied = ((BOOL (*)(id, SEL, id))objc_msgSend)(self.virtualDisplay, applySel, settings);
    if (applied) {
        if (![self selectDisplayModeLogicalWidth:logW logicalHeight:logH scale:(uint8_t)s]) {
            [self refreshCurrentModeFromDisplay];
        }
        [self pinToMainDisplayCorner];
    }
    return applied;
}

- (BOOL)pinToMainDisplayCorner {
    if (self.displayID == kCGNullDirectDisplay) return NO;
    CGDirectDisplayID mainID = CGMainDisplayID();
    CGRect mainBounds = CGDisplayBounds(mainID);
    int32_t originX = (int32_t)CGRectGetMaxX(mainBounds) - 1;
    int32_t originY = (int32_t)CGRectGetMaxY(mainBounds) - 1;

    CGDisplayConfigRef cfg = NULL;
    if (CGBeginDisplayConfiguration(&cfg) != kCGErrorSuccess) return NO;
    CGConfigureDisplayOrigin(cfg, self.displayID, originX, originY);
    CGError err = CGCompleteDisplayConfiguration(cfg, kCGConfigureForSession);
    return err == kCGErrorSuccess;
}

- (void)teardown {
    if (self.displayID != kCGNullDirectDisplay || self.hasDisplayModeOverride) {
        // Always release session-scoped display configuration (including pinToMainDisplayCorner
        // and CGDisplaySetDisplayMode overrides) BEFORE dropping virtualDisplay so WindowServer
        // immediately unregisters the virtual monitor without leaving ghost displays behind.
        CGRestorePermanentDisplayConfiguration();
        self.hasDisplayModeOverride = NO;
    }
    self.virtualDisplay = nil;
    self.displayID = kCGNullDirectDisplay;
}

@end
