import Darwin
import Foundation

/// Dynamic C-ABI bridge for v0.3 Rust symbols (`vela_server_send_cursor_update` and
/// `vela_server_set_target_fps_cap`) so `VelaHostCore` builds cleanly in parallel with `core-v03`
/// without editing `vela_ffi.h`, and automatically resolves live Rust symbols once linked.
public enum VelaV03FFILoader {
    /// Frozen v0.3 FFI event kind for raw 24-byte big-endian `FastInputPacket` (`VELA_EVENT_FAST_INPUT`).
    public static let eventFastInput: UInt32 = 7

    private typealias SendCursorUpdateFn = @convention(c) (
        OpaquePointer?,
        Bool,
        UInt16,
        UInt16,
        UInt16,
        UInt16,
        Float,
        Float,
        UInt64,
        UnsafePointer<UInt8>?,
        Int
    ) -> Bool

    private typealias SetTargetFpsCapFn = @convention(c) (
        OpaquePointer?,
        UInt8,
        UInt32
    ) -> Bool

    // RTLD_DEFAULT on Darwin is `(void *)-2`.
    private static var rtldDefault: UnsafeMutableRawPointer? {
        UnsafeMutableRawPointer(bitPattern: -2)
    }

    private static let sendCursorUpdateSym: SendCursorUpdateFn? = {
        guard let ptr = dlsym(rtldDefault, "vela_server_send_cursor_update") else { return nil }
        return unsafeBitCast(ptr, to: SendCursorUpdateFn.self)
    }()

    private static let setTargetFpsCapSym: SetTargetFpsCapFn? = {
        guard let ptr = dlsym(rtldDefault, "vela_server_set_target_fps_cap") else { return nil }
        return unsafeBitCast(ptr, to: SetTargetFpsCapFn.self)
    }()

    /// Sends a binary cursor position/shape update (`UniStreamKind::CursorUpdate = 0x06`) to the connected client.
    /// Returns `false` safely when running against a pre-v0.3 `libvela_ffi.a`.
    // TODO(v0.3-merge): switch to direct C symbol `vela_server_send_cursor_update` after merging `core-v03` to prevent linker dead-stripping.
    @discardableResult
    public static func sendCursorUpdate(
        handle: OpaquePointer?,
        update: VelaCursorUpdate
    ) -> Bool {
        guard let handle, let fn = sendCursorUpdateSym else { return false }
        if update.pngBytes.isEmpty {
            return fn(
                handle,
                update.visible,
                update.hotX,
                update.hotY,
                update.width,
                update.height,
                update.xNorm,
                update.yNorm,
                update.shapeHash,
                nil,
                0
            )
        }
        return update.pngBytes.withUnsafeBytes { buf in
            let base = buf.baseAddress?.assumingMemoryBound(to: UInt8.self)
            return fn(
                handle,
                update.visible,
                update.hotX,
                update.hotY,
                update.width,
                update.height,
                update.xNorm,
                update.yNorm,
                update.shapeHash,
                base,
                update.pngBytes.count
            )
        }
    }

    /// Updates the active Rust session ABR controller's FPS & bitrate ceiling (e.g. `120` fps / `50_000` kbps).
    /// Returns `false` safely when running against a pre-v0.3 `libvela_ffi.a`.
    // TODO(v0.3-merge): switch to direct C symbol `vela_server_set_target_fps_cap` after merging `core-v03` to prevent linker dead-stripping.
    @discardableResult
    public static func setTargetFpsCap(
        handle: OpaquePointer?,
        maxFps: UInt8,
        maxBitrateKbps: UInt32
    ) -> Bool {
        guard let handle, let fn = setTargetFpsCapSym else { return false }
        return fn(handle, maxFps, maxBitrateKbps)
    }
}
