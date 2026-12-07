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

/// Creates a virtual display supporting both landscape and portrait HiDPI modes.
/// `logicalLong` / `logicalShort` are logical points (e.g., 1400 x 630 for @2x 2800 x 1260).
- (nullable instancetype)initWithName:(NSString *)name
                          logicalLong:(uint32_t)logicalLong
                         logicalShort:(uint32_t)logicalShort
                                scale:(uint8_t)scale
                             portrait:(BOOL)startPortrait;

/// Switches in-place between pre-registered Portrait and Landscape modes on the same displayID.
- (BOOL)applyOrientationPortrait:(BOOL)portrait
                     logicalLong:(uint32_t)logicalLong
                    logicalShort:(uint32_t)logicalShort
                           scale:(uint8_t)scale;

/// Refreshes `currentWidth`, `currentHeight`, `currentLogicalWidth`, `currentLogicalHeight`,
/// and `currentScale` directly from live CoreGraphics (`CGDisplayCopyDisplayMode`).
- (void)refreshCurrentModeFromDisplay;

/// Positions this virtual display at a 1px diagonal corner touch of the main display
/// so the physical Mac mouse does not accidentally wander off into the virtual screen.
- (BOOL)pinToMainDisplayCorner;

/// Destroys the virtual display cleanly.
- (void)teardown;

@end

NS_ASSUME_NONNULL_END
