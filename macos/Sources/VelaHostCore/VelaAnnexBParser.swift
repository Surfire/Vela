import Foundation

/// Zero-copy Annex-B H.264/HEVC NAL unit scanner for the macOS Desktop Viewer hot path.
///
/// Scans `Data` directly via `withUnsafeBytes` returning byte ranges without copying the
/// frame into `[UInt8]` or allocating intermediate per-NAL `Data` buffers.
public enum VelaAnnexBParser {
    /// Returns the payload byte ranges (excluding 3-byte `00 00 01` and 4-byte `00 00 00 01`
    /// start codes) for every non-empty NAL unit in `data`.
    public static func nalUnitRanges(in data: Data) -> [Range<Int>] {
        let count = data.count
        guard count >= 4 else { return [] }
        return data.withUnsafeBytes { raw -> [Range<Int>] in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else {
                return []
            }
            var ranges: [Range<Int>] = []
            ranges.reserveCapacity(8)
            var i = 0
            var nalStart = -1

            while i < count {
                // Fast-skip non-zero bytes in the inner loop (vast majority of encoded payloads).
                if base[i] != 0 {
                    i += 1
                    continue
                }
                let is4Byte = (i + 3 < count)
                    && base[i + 1] == 0
                    && base[i + 2] == 0
                    && base[i + 3] == 1
                let is3Byte = !is4Byte
                    && (i + 2 < count)
                    && base[i + 1] == 0
                    && base[i + 2] == 1

                if is4Byte || is3Byte {
                    if nalStart >= 0 && i > nalStart {
                        ranges.append(nalStart..<i)
                    }
                    i += is4Byte ? 4 : 3
                    nalStart = i
                } else {
                    i += 1
                }
            }
            if nalStart >= 0 && nalStart < count {
                ranges.append(nalStart..<count)
            }
            return ranges
        }
    }

    /// Writes 4-byte big-endian length-prefixed AVCC/HVCC NAL units directly into `destination`,
    /// returning total bytes written.
    @discardableResult
    public static func writeLengthPrefixed(
        from source: Data,
        ranges: [Range<Int>],
        into destination: UnsafeMutableRawPointer,
        capacity: Int
    ) -> Int {
        source.withUnsafeBytes { raw -> Int in
            guard let srcBase = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else {
                return 0
            }
            let dstBase = destination.assumingMemoryBound(to: UInt8.self)
            var offset = 0
            for range in ranges {
                let len = range.count
                guard len > 0, offset + 4 + len <= capacity else { continue }
                let u32 = UInt32(len)
                dstBase[offset] = UInt8((u32 >> 24) & 0xFF)
                dstBase[offset + 1] = UInt8((u32 >> 16) & 0xFF)
                dstBase[offset + 2] = UInt8((u32 >> 8) & 0xFF)
                dstBase[offset + 3] = UInt8(u32 & 0xFF)
                offset += 4
                memcpy(dstBase.advanced(by: offset), srcBase.advanced(by: range.lowerBound), len)
                offset += len
            }
            return offset
        }
    }
}
