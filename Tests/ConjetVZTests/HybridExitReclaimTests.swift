import ConjetCore
import XCTest

@testable import ConjetVZ

final class HybridExitReclaimTests: XCTestCase {
    func testLateReleaseChecksOnceAndOnlyWhileRSSRemainsHigh() {
        for rss in [nil, 2111, 2112] {
            var reclaim = HybridExitReclaim(largeExitDelay: .milliseconds(1), followUpDelay: .milliseconds(30))
            reclaim.readyMiB = 2048
            let checked = DispatchSemaphore(value: 0)
            let compacted = DispatchSemaphore(value: 0)
            let currentRSS: @Sendable () -> Int? = {
                checked.signal()
                return rss
            }
            reclaim.schedule(residentMiB: 2560, currentResidentMiB: currentRSS) {
                compacted.signal()
                return true
            }
            XCTAssertEqual(compacted.wait(timeout: .now() + 1), .success)
            XCTAssertEqual(checked.wait(timeout: .now() + 1), .success)
            XCTAssertEqual(compacted.wait(timeout: .now() + 0.2), rss == 2112 ? .success : .timedOut)
            XCTAssertEqual(checked.wait(timeout: .now() + 0.1), .timedOut)
            XCTAssertTrue(reclaim.finish())
        }
    }

    func testDeferredCheckCanBeReplacedAndCancelledWithoutDelayingShutdown() {
        var reclaim = HybridExitReclaim(largeExitDelay: .milliseconds(1), followUpDelay: .seconds(10))
        reclaim.readyMiB = 2048
        let entered = DispatchSemaphore(value: 0)
        let currentRSS: @Sendable () -> Int? = {
            XCTFail("Superseded check should not sample RSS")
            return nil
        }
        for second in [0, 12] {
            reclaim.schedule(residentMiB: 2560, now: TimeInterval(second), currentResidentMiB: currentRSS) {
                entered.signal()
                return true
            }
            XCTAssertEqual(entered.wait(timeout: .now() + 1), .success)
            // Allow the worker to return and schedule the deferred check.
            XCTAssertEqual(entered.wait(timeout: .now() + 0.05), .timedOut)
        }
        XCTAssertTrue(reclaim.finish())
    }

    func testNoDeferredCheckAfterSmallExitOrSkippedCompaction() {
        for rss in [2559, 2560] {
            var reclaim = HybridExitReclaim(largeExitDelay: .milliseconds(1), followUpDelay: .milliseconds(20))
            reclaim.readyMiB = 2048
            let entered = DispatchSemaphore(value: 0)
            let unexpected: @Sendable () -> Int? = {
                XCTFail("An ineligible exit scheduled a follow-up")
                return nil
            }
            reclaim.schedule(residentMiB: rss, currentResidentMiB: unexpected) {
                entered.signal()
                return rss < 2560
            }
            XCTAssertEqual(entered.wait(timeout: .now() + 1), .success)
            XCTAssertEqual(entered.wait(timeout: .now() + 0.1), .timedOut)
            XCTAssertTrue(reclaim.finish())
        }
    }

    func testOnlyOneCheckRunsAndSmallExitsDoNotConsumeCooldown() {
        var reclaim = HybridExitReclaim()
        let entered = DispatchSemaphore(value: 0)
        let release = DispatchSemaphore(value: 0)
        let unexpected = DispatchSemaphore(value: 0)
        let rejected: @Sendable () -> Bool = {
            unexpected.signal()
            return false
        }
        reclaim.schedule(residentMiB: 4096, now: 0, work: rejected)
        reclaim.readyMiB = 2100
        reclaim.schedule(residentMiB: 2227, now: 1, work: rejected)
        reclaim.schedule(residentMiB: 2228, now: 2) {
            entered.signal()
            _ = release.wait(timeout: .now() + 2)
            return true
        }
        XCTAssertEqual(entered.wait(timeout: .now() + 1), .success)
        reclaim.schedule(residentMiB: 4096, now: 32, work: rejected)
        release.signal()
        XCTAssertTrue(reclaim.finish())
        XCTAssertEqual(unexpected.wait(timeout: .now()), .timedOut)
    }

    func testCooldownSurvivesCompletion() {
        var reclaim = HybridExitReclaim(largeExitDelay: .milliseconds(10))
        reclaim.readyMiB = 2048
        let entered = DispatchSemaphore(value: 0)
        let skipped: @Sendable () -> Bool = {
            entered.signal()
            return false
        }
        reclaim.schedule(residentMiB: 3072, now: 0, work: skipped)
        XCTAssertEqual(entered.wait(timeout: .now() + 1), .success)
        XCTAssertTrue(reclaim.finish())
        reclaim.schedule(residentMiB: 3072, now: 29) {
            XCTFail("Probe admitted during cooldown")
            return false
        }
        reclaim.schedule(residentMiB: 3072, now: 30, work: skipped)
        XCTAssertEqual(entered.wait(timeout: .now() + 1), .success)
        XCTAssertTrue(reclaim.finish())
    }

    func testExitsDuringCooldownThenShutdownConsumeCompletionOnlyOnce() {
        var reclaim = HybridExitReclaim()
        reclaim.readyMiB = 2048
        let entered = DispatchSemaphore(value: 0)
        reclaim.schedule(residentMiB: 2304, now: 0) {
            entered.signal()
            return false
        }
        XCTAssertEqual(entered.wait(timeout: .now() + 1), .success)
        // Let a subsequent exit observe completion during cooldown.
        // Shutdown must be safe even after several such events.
        for second in 1...3 {
            reclaim.schedule(residentMiB: 2304, now: TimeInterval(second)) {
                entered.signal()
                return false
            }
            XCTAssertEqual(entered.wait(timeout: .now() + 0.05), .timedOut)
        }
        XCTAssertTrue(reclaim.finish())
        XCTAssertTrue(reclaim.finish())
    }

    func testLargeExitsSettleAndShutdownCancelsTheNextCheckImmediately() {
        var reclaim = HybridExitReclaim()
        reclaim.readyMiB = 2048
        let entered = DispatchSemaphore(value: 0)
        reclaim.schedule(residentMiB: 2560, now: 0) {
            entered.signal()
            return true
        }
        XCTAssertEqual(entered.wait(timeout: .now() + 1.5), .timedOut)
        XCTAssertEqual(entered.wait(timeout: .now() + 1.5), .success)
        XCTAssertTrue(reclaim.finish())
        reclaim.schedule(residentMiB: 2560, now: 12) {
            entered.signal()
            return true
        }
        let before = ProcessInfo.processInfo.systemUptime
        reclaim.cancel()
        XCTAssertTrue(reclaim.finish())
        XCTAssertLessThan(ProcessInfo.processInfo.systemUptime - before, 1)
        XCTAssertEqual(entered.wait(timeout: .now()), .timedOut)
    }

    func testExitDuringSettlingCannotReplacePendingCheck() {
        var reclaim = HybridExitReclaim(largeExitDelay: .milliseconds(100))
        reclaim.readyMiB = 2048
        let entered = DispatchSemaphore(value: 0)
        reclaim.schedule(residentMiB: 2560, now: 0) {
            entered.signal()
            return true
        }
        reclaim.schedule(residentMiB: 2400, now: 35) {
            XCTFail("Unexpected second request while the first is pending")
            return false
        }
        XCTAssertEqual(entered.wait(timeout: .now() + 1), .success)
        XCTAssertTrue(reclaim.finish())
    }

    func testRepeatedLargeExitsRequireConfirmedCompactionForShorterCooldown() {
        var reclaim = HybridExitReclaim(largeExitDelay: .milliseconds(10))
        reclaim.readyMiB = 2048
        let entered = DispatchSemaphore(value: 0)
        func check(_ now: TimeInterval, rss: Int = 2560, compacted: Bool) {
            reclaim.schedule(residentMiB: rss, now: now) {
                entered.signal()
                return compacted
            }
            XCTAssertEqual(entered.wait(timeout: .now() + 1), .success)
            XCTAssertTrue(reclaim.finish())
        }
        func reject(_ now: TimeInterval, rss: Int = 2560) {
            reclaim.schedule(residentMiB: rss, now: now) {
                XCTFail("Unexpected compaction at \(now)")
                return false
            }
            XCTAssertTrue(reclaim.finish())
        }
        check(0, compacted: true)
        reject(9.99)
        reject(10, rss: 2559)
        check(10, compacted: true)
        check(27, compacted: false)
        reject(56.99, rss: 4096)
        check(57, compacted: true)
        reject(86.99, rss: 2176)
        check(87, rss: 2176, compacted: false)
    }

    func testGuestOnlyCompactsFragmentedFreeMemoryWithDefaultPolicy() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: root) }
        let triggers = [0, 1].map { root.appendingPathComponent("node\($0)/compact") }
        for trigger in triggers {
            try FileManager.default.createDirectory(
                at: trigger.deletingLastPathComponent(), withIntermediateDirectories: true)
        }
        let fixture = #"""
            qa=$1
            echo() {
                command echo "$@"
                if [ "$1" = 1 ]; then
                    printf x >>"$qa/count"
                fi
            }
            sleep() {
                test "$1" = 0.5
                test "$(cat "$qa/count")" = x
                cat "$qa/after" >"$qa/buddy"
            }
            """#
        let script = HybridExitReclaim.script
            .replacingOccurrences(of: "/sys/devices/system/node/", with: "$qa/")
            .replacingOccurrences(of: "/proc/sys/vm/compaction_proactiveness", with: #""$qa/policy""#)
            .replacingOccurrences(
                of: "/sys/module/page_reporting/parameters/page_reporting_order", with: #""$qa/order""#
            )
            .replacingOccurrences(of: "/proc/buddyinfo", with: #""$qa/buddy""#)
        func check(
            _ zones: String, policy: Int = 20, order: Int = 2, expectedNode: Int? = nil,
            after: String = "", retry: Bool = false
        ) throws {
            let files = [
                ("policy", "\(policy)"), ("order", "\(order)"), ("buddy", zones), ("after", after), ("count", ""),
            ]
            for (name, data) in files {
                try data.write(to: root.appendingPathComponent(name), atomically: true, encoding: .utf8)
            }
            for trigger in triggers {
                try Data().write(to: trigger)
            }
            let result = try ProcessRunner.run(
                "/bin/sh", ["-ec", fixture + "\n" + script, "test", root.path], timeoutSeconds: 1)
            XCTAssertTrue(result.succeeded, result.stderr)
            let count = try String(contentsOf: root.appendingPathComponent("count"), encoding: .utf8)
            XCTAssertEqual(count, expectedNode == nil ? "" : retry ? "xx" : "x")
            for (node, trigger) in triggers.enumerated() {
                XCTAssertEqual(try String(contentsOf: trigger, encoding: .utf8), expectedNode == node ? "1\n" : "")
            }
            XCTAssertEqual(result.stdout.trimmingCharacters(in: .newlines), expectedNode == nil ? "" : "compacted")
        }
        let ample = "Node 0, zone DMA32 0 0 0 0 0 0 0 0 0 192 0"
        let fragmented = "Node 0, zone Normal 0 0 0 0 0 0 0 0 128 0 0"
        try check(ample)
        try check(fragmented)
        try check(ample + "\n" + fragmented, policy: 0)
        try check(ample + "\n" + fragmented, order: 9)
        try check(ample + "\n" + fragmented, order: 5)
        try check(ample + "\n" + fragmented, order: 3)
        let eligible = ample + "\n" + fragmented
        try check(eligible, expectedNode: 0)
        try check(ample + "\n" + fragmented.replacingOccurrences(of: "0,", with: "1,"))
        try check(eligible.replacingOccurrences(of: "0,", with: "2,"))  // missing node control
        try check(eligible.replacingOccurrences(of: "0,", with: "../0,"))
        try check(eligible.replacingOccurrences(of: "128", with: "128x"))
        let other = eligible.replacingOccurrences(of: "0,", with: "1,")
        try check(other + "\n" + eligible, expectedNode: 0)
        try check(eligible + "\n" + other.replacingOccurrences(of: "128", with: "129"), expectedNode: 1)
        let stranded = "Node 0, zone Normal 8192 0 0 0 0 0 0 0 96 0 0"
        let residual = ample + "\n" + stranded
        try check(eligible, expectedNode: 0, after: residual, retry: true)
        try check(eligible, expectedNode: 0, after: residual.replacingOccurrences(of: "0,", with: "1,"))
        try check(eligible, expectedNode: 0, after: eligible)
        try check(eligible, expectedNode: 0, after: stranded)
        try check(residual, expectedNode: 0, after: ample)
        let almost = "Node 0, zone Normal 8191 0 0 0 0 0 0 0 97 0 0"
        let orderFour = "Node 0, zone Normal 0 0 0 0 512 0 0 0 96 0 0"
        let orderFive = "Node 0, zone Normal 0 0 0 0 0 256 0 0 96 0 0"
        try check(eligible, expectedNode: 0, after: ample + "\n" + almost)
        try check(eligible, expectedNode: 0, after: ample + "\n" + orderFour, retry: true)
        try check(eligible, expectedNode: 0, after: ample + "\n" + orderFive)
        try check(eligible, expectedNode: 0, after: residual + "\n" + other, retry: true)
    }
}
