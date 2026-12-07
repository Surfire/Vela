#import "VelaVirtualDisplayShim.h"
#import <objc/message.h>
#import <objc/runtime.h>

@interface VelaVirtualDisplayShim ()
@property (nonatomic, strong, nullable) id virtualDisplay;
@property (nonatomic, readwrite) CGDirectDisplayID displayID;
@property (nonatomic, readwrite) uint32_t currentWidth;
@property (nonatomic, readwrite) uint32_t currentHeight;
@property (nonatomic, readwrite) uint8_t currentScale;
@end

@implementation VelaVirtualDisplayShim

static id _Nullable createMode(uint32_t width, uint32_t height, double refreshRate) {
    Class modeCls = NSClassFromString(@"CGVirtualDisplayMode");
    if (!modeCls) return nil;
    id allocObj = ((id (*)(Class, SEL))objc_msgSend)(modeCls, sel_registerName("alloc"));
    SEL initSel = sel_registerName("initWithWidth:height:refreshRate:");
    if (![allocObj respondsToSelector:initSel]) return nil;
    return ((id (*)(id, SEL, unsigned int, unsigned int, double))objc_msgSend)(
        allocObj, initSel, width, height, refreshRate
    );
}

static NSArray *buildDualOrientationModes(uint32_t logicalLong, uint32_t logicalShort, uint8_t scale, BOOL preferPortraitFirst) {
    NSMutableArray *modes = [NSMutableArray array];
    uint32_t s = (scale >= 2) ? 2 : 1;

    uint32_t pW = logicalShort, pH = logicalLong;
    uint32_t lW = logicalLong,  lH = logicalShort;

    // Order preferred orientation first so WindowServer selects it on initial mount.
    uint32_t firstW  = preferPortraitFirst ? pW : lW;
    uint32_t firstH  = preferPortraitFirst ? pH : lH;
    uint32_t secondW = preferPortraitFirst ? lW : pW;
    uint32_t secondH = preferPortraitFirst ? lH : pH;

    // Primary orientation paired HiDPI modes
    id m1Phys = createMode(firstW * s, firstH * s, 60.0);
    if (m1Phys) [modes addObject:m1Phys];
    if (s == 2) {
        id m1Log = createMode(firstW, firstH, 60.0);
        if (m1Log) [modes addObject:m1Log];
    }

    // Secondary orientation paired HiDPI modes (pre-registered in the SAME display EDID!)
    id m2Phys = createMode(secondW * s, secondH * s, 60.0);
    if (m2Phys) [modes addObject:m2Phys];
    if (s == 2) {
        id m2Log = createMode(secondW, secondH, 60.0);
        if (m2Log) [modes addObject:m2Log];
    }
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
    uint32_t maxPixels = logicalLong * s;

    id desc = [[descCls alloc] init];
    [desc setValue:name forKey:@"name"];
    [desc setValue:@(maxPixels) forKey:@"maxPixelsWide"];
    [desc setValue:@(maxPixels) forKey:@"maxPixelsHigh"];
    CGSize sizeMM = CGSizeMake(155.0, 155.0);
    [desc setValue:[NSValue valueWithSize:sizeMM] forKey:@"sizeInMillimeters"];
    [desc setValue:@(0x5645) forKey:@"vendorID"];  // "VE"
    [desc setValue:@(0x4C41) forKey:@"productID"]; // "LA"
    [desc setValue:@(arc4random_uniform(100000) + 1) forKey:@"serialNum"];
    [desc setValue:dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0) forKey:@"queue"];

    SEL initDispSel = sel_registerName("initWithDescriptor:");
    id allocDisp = ((id (*)(Class, SEL))objc_msgSend)(dispCls, sel_registerName("alloc"));
    id display = ((id (*)(id, SEL, id))objc_msgSend)(allocDisp, initDispSel, desc);
    if (!display) {
        NSLog(@"[vela-vdisplay] initWithDescriptor returned nil (maxPixels=%u)", maxPixels);
        return nil;
    }

    self.virtualDisplay = display;
    NSNumber *did = [display valueForKey:@"displayID"];
    self.displayID = (CGDirectDisplayID)[did unsignedIntValue];

    // Pre-register BOTH Portrait and Landscape HiDPI modes ONCE in the display EDID.
    id settings = [[setCls alloc] init];
    [settings setValue:@(s >= 2 ? 1 : 0) forKey:@"hiDPI"];
    NSArray *modes = buildDualOrientationModes(logicalLong, logicalShort, (uint8_t)s, startPortrait);
    [settings setValue:modes forKey:@"modes"];

    SEL applySel = sel_registerName("applySettings:");
    BOOL applied = ((BOOL (*)(id, SEL, id))objc_msgSend)(display, applySel, settings);
    if (!applied) {
        NSLog(@"[vela-vdisplay] initial applySettings returned NO (displayID=%u)", self.displayID);
        self.virtualDisplay = nil;
        return nil;
    }

    uint32_t initLogW = startPortrait ? logicalShort : logicalLong;
    uint32_t initLogH = startPortrait ? logicalLong : logicalShort;
    self.currentWidth = initLogW * s;
    self.currentHeight = initLogH * s;
    self.currentScale = (uint8_t)s;

    // Select exact starting HiDPI mode and corner-pin to main display.
    [self selectDisplayModeLogicalWidth:initLogW logicalHeight:initLogH scale:(uint8_t)s];
    [self pinToMainDisplayCorner];
    return self;
}

- (BOOL)selectDisplayModeLogicalWidth:(uint32_t)logW logicalHeight:(uint32_t)logH scale:(uint8_t)scale {
    if (self.displayID == kCGNullDirectDisplay) return NO;
    NSDictionary *opts = @{ (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES };
    CFArrayRef allModes = CGDisplayCopyAllDisplayModes(self.displayID, (__bridge CFDictionaryRef)opts);
    if (!allModes) return NO;

    uint32_t targetPixW = logW * (scale >= 2 ? 2 : 1);
    uint32_t targetPixH = logH * (scale >= 2 ? 2 : 1);
    CGDisplayModeRef best = NULL;

    CFIndex count = CFArrayGetCount(allModes);
    for (CFIndex i = 0; i < count; i++) {
        CGDisplayModeRef m = (CGDisplayModeRef)CFArrayGetValueAtIndex(allModes, i);
        size_t mw = CGDisplayModeGetWidth(m);
        size_t mh = CGDisplayModeGetHeight(m);
        size_t pw = CGDisplayModeGetPixelWidth(m);
        size_t ph = CGDisplayModeGetPixelHeight(m);
        if (mw == logW && mh == logH && pw == targetPixW && ph == targetPixH) {
            best = m;
            break;
        }
        if (!best && mw == logW && mh == logH) {
            best = m;
        }
    }

    BOOL ok = NO;
    if (best) {
        CGError err = CGDisplaySetDisplayMode(self.displayID, best, NULL);
        if (err == kCGErrorSuccess) {
            self.currentWidth = (uint32_t)CGDisplayModeGetPixelWidth(best);
            self.currentHeight = (uint32_t)CGDisplayModeGetPixelHeight(best);
            self.currentScale = (CGDisplayModeGetPixelWidth(best) > CGDisplayModeGetWidth(best)) ? 2 : 1;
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

    // 1. Try instant native CoreGraphics mode switch if the rotated mode is already exposed.
    if ([self selectDisplayModeLogicalWidth:logW logicalHeight:logH scale:(uint8_t)s]) {
        [self pinToMainDisplayCorner];
        return YES;
    }

    // 2. Fallback: update CGVirtualDisplaySettings in-place on the SAME displayID (verified on macOS 27).
    Class setCls = NSClassFromString(@"CGVirtualDisplaySettings");
    if (!setCls) return NO;
    id settings = [[setCls alloc] init];
    [settings setValue:@(s >= 2 ? 1 : 0) forKey:@"hiDPI"];
    NSMutableArray *modes = [NSMutableArray array];
    id mPhys = createMode(logW * s, logH * s, 60.0);
    if (mPhys) [modes addObject:mPhys];
    if (s == 2) {
        id mLog = createMode(logW, logH, 60.0);
        if (mLog) [modes addObject:mLog];
    }
    [settings setValue:modes forKey:@"modes"];
    SEL applySel = sel_registerName("applySettings:");
    BOOL applied = ((BOOL (*)(id, SEL, id))objc_msgSend)(self.virtualDisplay, applySel, settings);
    if (applied) {
        self.currentWidth = logW * s;
        self.currentHeight = logH * s;
        self.currentScale = (uint8_t)s;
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
    self.virtualDisplay = nil;
    self.displayID = kCGNullDirectDisplay;
}

@end
