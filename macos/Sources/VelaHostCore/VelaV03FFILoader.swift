import CVelaCore
import Foundation

/// Direct C-ABI bridge for v0.3 Rust symbols (`vela_server_send_cursor_update` and
/// `vela_server_set_target_fps_cap`) linked directly against `libvela_ffi.a`.
public enum VelaV03FFILoader {
    /// Frozen v0.3 FFI event kind for raw 24-byte big-endian `FastInputPacket` (`VELA_EVENT_FAST_INPUT`).
    public static let eventFastInput: UInt32 = UInt32(VELA_EVENT_FAST_INPUT)

    /// Sends a binary cursor position/shape update (`UniStreamKind::CursorUpdate = 0x06`) to the connected client.
    @discardableResult
    public static func sendCursorUpdate(
        handle: OpaquePointer?,
        update: VelaCursorUpdate
    ) -> Bool {
        guard let handle else { return false }
        if update.pngBytes.isEmpty {
            return vela_server_send_cursor_update_ex(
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
                0,
                update.inBounds,
                update.inputEchoSeq
            )
        }
        return update.pngBytes.withUnsafeBytes { buf in
            let base = buf.baseAddress?.assumingMemoryBound(to: UInt8.self)
            return vela_server_send_cursor_update_ex(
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
                update.pngBytes.count,
                update.inBounds,
                update.inputEchoSeq
            )
        }
    }

    /// Updates the active Rust session ABR controller's FPS & bitrate ceiling (e.g. `120` fps / `50_000` kbps).
    @discardableResult
    public static func setTargetFpsCap(
        handle: OpaquePointer?,
        maxFps: UInt8,
        maxBitrateKbps: UInt32
    ) -> Bool {
        guard let handle else { return false }
        return vela_server_set_target_fps_cap(handle, maxFps, maxBitrateKbps)
    }
}
