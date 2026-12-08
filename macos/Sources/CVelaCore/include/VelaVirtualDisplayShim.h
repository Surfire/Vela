#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>

NS_ASSUME_NONNULL_BEGIN

/// Safe Objective-C runtime bridge around macOS CoreGraphics CGVirtualDisplay SPI.
/// Creates a single persistent HiDPI extended virtual display with pre-registered
/// Landscape + Portrait modes so orientation switches happen in-place without
/// destroying/recreating the display (avoiding WindowServer flicker storms).
@interface VelaVirtualDisplayShim : NSObject

@property (nonatomic, readonly) CGDirectDisplayID displayID;
@property (nonatomic, readonly) uint32_t currentWidth;
@property (nonatomic, readonly) uint32_t currentHeight;
@property (nonatomic, readonly) uint32_t currentLogicalWidth;
@property (nonatomic, readonly) uint32_t currentLogicalHeight;
@property (nonatomic, readonly) uint8_t currentScale;
@property (nonatomic, readonly) double currentRefreshRate;
@property (nonatomic, readonly) NSInteger currentPlacement;

/// Creates a virtual display supporting both landscape and portrait HiDPI modes at 60Hz (corner-pinned).
/// `logicalLong` / `logicalShort` are logical points (e.g., 1400 x 630 for @2x 2800 x 1260).
- (nullable instancetype)initWithName:(NSString *)name
                          logicalLong:(uint32_t)logicalLong
                         logicalShort:(uint32_t)logicalShort
                                scale:(uint8_t)scale
                             portrait:(BOOL)startPortrait;

/// Creates a virtual display with configurable refresh rate (60.0 or 120.0 Hz) and placement
/// (`0 = corner`, `1 = right`, `2 = left`).
- (nullable instancetype)initWithName:(NSString *)name
                          logicalLong:(uint32_t)logicalLong
                         logicalShort:(uint32_t)logicalShort
                                scale:(uint8_t)scale
                             portrait:(BOOL)startPortrait
                          refreshRate:(double)refreshRate
                            placement:(NSInteger)placement;

/// Switches in-place between pre-registered Portrait and Landscape modes on the same displayID.
- (BOOL)applyOrientationPortrait:(BOOL)portrait
                     logicalLong:(uint32_t)logicalLong
                    logicalShort:(uint32_t)logicalShort
                           scale:(uint8_t)scale;

/// Switches in-place orientation/resolution/refresh-rate on the same displayID.
- (BOOL)applyOrientationPortrait:(BOOL)portrait
                     logicalLong:(uint32_t)logicalLong
                    logicalShort:(uint32_t)logicalShort
                           scale:(uint8_t)scale
                     refreshRate:(double)refreshRate;

/// Refreshes `currentWidth`, `currentHeight`, `currentLogicalWidth`, `currentLogicalHeight`,
/// `currentScale`, and `currentRefreshRate` directly from live CoreGraphics (`CGDisplayCopyDisplayMode`).
- (void)refreshCurrentModeFromDisplay;

/// Positions this virtual display relative to the main display:
/// - `0` (corner): 1px diagonal corner touch (`mainBounds.maxX - 1`, `mainBounds.maxY - 1`)
/// - `1` (right): flush right edge (`mainBounds.maxX`, `mainBounds.minY`)
/// - `2` (left): flush left edge (`mainBounds.minX - currentLogicalWidth`, `mainBounds.minY`)
- (BOOL)applyPlacement:(NSInteger)placement;

/// Positions this virtual display at a 1px diagonal corner touch of the main display
/// so the physical Mac mouse does not accidentally wander off into the virtual screen.
- (BOOL)pinToMainDisplayCorner;

/// Destroys the virtual display cleanly.
- (void)teardown;

@end

NS_ASSUME_NONNULL_END
