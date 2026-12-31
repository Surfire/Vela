import Foundation
import XCTest
@testable import VelaHostCore

/// Cross-platform golden contract test executing the shared
/// `core/vela-transport/tests/playout_pacer_contract_vectors.json` fixture through Swift's
/// `VelaAdaptivePlayoutPacer` (which delegates directly via C-ABI to Rust `AdaptivePlayoutPacer`).
final class PlayoutPacerContractTests: XCTestCase {
    private struct ContractFile: Decodable {
        let schema_version: Int
        let scenarios: [Scenario]
    }

    private struct Scenario: Decodable {
        let name: String
        let initial_fps: Int
        let steps: [Step]
        let expect_estimated_fps: Int?
        let expect_peak_jitter_ms_max: Double?
        let expect_anchor_arrival_ns: Int64?
        let stale_checks: [StaleCheck]?
    }

    private struct Step: Decodable {
        let now_ns: Int64
        let pts_us: UInt64
        let fallback_fps: Int
        let ull: Bool
        let last_input_ns: Int64
        let expect_paced: Bool
        let expect_min_offset_ns: Int64?
        let expect_max_offset_ns: Int64?
        let expect_min_gap_from_prev_ns: Int64?
    }

    private struct StaleCheck: Decodable {
        let backlog: Int
        let age_ms: Int
        let expect_drop: Bool
    }

    func testSwiftFfiAdaptivePlayoutPacerMatchesSharedContractVectors() throws {
        // Resolve repo root from `<repo>/macos/Tests/VelaHostCoreTests/PlayoutPacerContractTests.swift`.
        let fileURL = URL(fileURLWithPath: #filePath)
        let repoRoot = fileURL
            .deletingLastPathComponent() // VelaHostCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // macos
            .deletingLastPathComponent() // repo root
        let vectorsURL = repoRoot
            .appendingPathComponent("core/vela-transport/tests/playout_pacer_contract_vectors.json")
        let data = try Data(contentsOf: vectorsURL)
        let contract = try JSONDecoder().decode(ContractFile.self, from: data)
        XCTAssertEqual(contract.schema_version, 1)
        XCTAssertFalse(contract.scenarios.isEmpty)

        for scenario in contract.scenarios {
            var pacer = VelaAdaptivePlayoutPacer(initialFps: scenario.initial_fps)
            var prevTs: Int64? = nil

            for (idx, step) in scenario.steps.enumerated() {
                let out = pacer.computeRenderTimestampNs(
                    nowNs: step.now_ns,
                    framePtsUs: step.pts_us,
                    fallbackFps: step.fallback_fps,
                    ultraLowLatency: step.ull,
                    lastUserInputNs: step.last_input_ns
                )
                XCTAssertEqual(
                    out != nil,
                    step.expect_paced,
                    "scenario=\(scenario.name) step #\(idx): expected paced=\(step.expect_paced), got \(String(describing: out))"
                )
                if let ts = out {
                    XCTAssertGreaterThanOrEqual(
                        ts,
                        step.now_ns,
                        "scenario=\(scenario.name) step #\(idx): render ts < nowNs"
                    )
                    let offset = ts - step.now_ns
                    if let minOff = step.expect_min_offset_ns {
                        XCTAssertGreaterThanOrEqual(
                            offset,
                            minOff,
                            "scenario=\(scenario.name) step #\(idx): offset \(offset) < min \(minOff)"
                        )
                    }
                    if let maxOff = step.expect_max_offset_ns {
                        XCTAssertLessThanOrEqual(
                            offset,
                            maxOff,
                            "scenario=\(scenario.name) step #\(idx): offset \(offset) > max \(maxOff)"
                        )
                    }
                    if let minGap = step.expect_min_gap_from_prev_ns, let prev = prevTs {
                        XCTAssertGreaterThanOrEqual(
                            ts - prev,
                            minGap,
                            "scenario=\(scenario.name) step #\(idx): gap \(ts - prev) < min \(minGap)"
                        )
                    }
                    prevTs = ts
                } else {
                    prevTs = nil
                }
            }

            if let expectedFps = scenario.expect_estimated_fps {
                XCTAssertEqual(
                    pacer.estimatedCadenceFps,
                    expectedFps,
                    "scenario=\(scenario.name): estimatedCadenceFps mismatch"
                )
            }
            if let maxJitter = scenario.expect_peak_jitter_ms_max {
                XCTAssertLessThanOrEqual(
                    pacer.peakJitterMs,
                    maxJitter,
                    "scenario=\(scenario.name): peakJitterMs exceeded max"
                )
            }
            if let expectedAnchor = scenario.expect_anchor_arrival_ns {
                XCTAssertEqual(
                    pacer.debugAnchorArrivalNsForTesting,
                    expectedAnchor,
                    "scenario=\(scenario.name): anchorArrivalNs mismatch"
                )
            }
            if let staleChecks = scenario.stale_checks {
                for (idx, check) in staleChecks.enumerated() {
                    XCTAssertEqual(
                        pacer.shouldDropStaleDecodedFrame(
                            backlogFrames: check.backlog,
                            frameAgeMs: check.age_ms
                        ),
                        check.expect_drop,
                        "scenario=\(scenario.name) stale_check #\(idx)"
                    )
                }
            }
        }
    }
}
