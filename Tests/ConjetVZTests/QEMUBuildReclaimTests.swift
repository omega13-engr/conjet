import ConjetCore
import XCTest

@testable import ConjetVZ

final class QEMUBuildReclaimTests: XCTestCase {
    func testBootPreparationRunsOnceOffTheReadyPathAndDrainsOnShutdown() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? fm.removeItem(at: root) }
        let helper = root.appendingPathComponent("watch")
        try "#!/bin/sh\nread -r line || exit 0\n".write(to: helper, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helper.path)

        let entered = DispatchSemaphore(value: 0)
        let ready = DispatchSemaphore(value: 0)
        let completed = DispatchSemaphore(value: 0)
        let monitor = try QEMUBuildReclaim(
            helper: helper, socket: root.appendingPathComponent("docker.sock"),
            prepare: {
                entered.signal()
                if ready.wait(timeout: .now() + 2) == .success { completed.signal() }
            },
            footprint: { nil }, reclaim: { _ in XCTFail("Unexpected reclaim during preparation") })
        XCTAssertEqual(entered.wait(timeout: .now() + 1), .success)
        ready.signal()
        XCTAssertTrue(monitor.finish())
        XCTAssertEqual(completed.wait(timeout: .now()), .success)
        XCTAssertEqual(entered.wait(timeout: .now()), .timedOut)
        XCTAssertFalse(monitor.isRunning)
    }

    func testOnlyCurrentFailedBatchConsumesItsFootprintGrowth() {
        var batch = QEMUBuildReclaim.Batch()
        func consume(_ input: String, _ size: Int?) -> Int? {
            batch.consume(Array(input.utf8)) { size }
        }
        XCTAssertNil(consume("!", 2048))
        XCTAssertNil(consume("+", 512))
        XCTAssertNil(consume("-", 4096))
        XCTAssertNil(consume("!", 5000))
        XCTAssertNil(consume("+", 1024))
        XCTAssertEqual(consume("!", 1536), 512)
        XCTAssertNil(consume("+", 1500))
        XCTAssertNil(consume("!+", 1800))
        XCTAssertEqual(consume("!", 1900), 100)
        XCTAssertNil(consume("+", 2048))
        XCTAssertEqual(consume("!", 1024), 0)
        XCTAssertNil(consume("+", nil))
        XCTAssertNil(consume("!", 1024))
        XCTAssertNil(consume("+", 1000))
        XCTAssertNil(consume("!", nil))
    }

    func testGuestTriggerAndReclaimBudget() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? fm.removeItem(at: root) }
        let stats = root.appendingPathComponent("memory.stat")
        let request = root.appendingPathComponent("memory.reclaim")
        let trigger = root.appendingPathComponent("report_trigger")
        let other = root.appendingPathComponent("docker/cgroup.events")
        func run(_ growth: Int, inactive: Int = 800, expected: Int? = nil) throws {
            let script = QEMUBuildReclaim.script(growthMiB: growth, reserveMiB: 128)
                .replacingOccurrences(of: "/sys/fs/cgroup", with: #""$1""#)
                .replacingOccurrences(of: "/sys/module/page_reporting/parameters", with: #""$1""#)
            let metadata = "inactive_file \(inactive << 20)\nfile_dirty \(24 << 20)\nfile_writeback \(8 << 20)\n"
            try Data(metadata.utf8).write(to: stats)
            try Data().write(to: trigger)
            try Data().write(to: request)
            let result = try ProcessRunner.run("/bin/sh", ["-ec", script, "reclaim", root.path], timeoutSeconds: 1)
            XCTAssertTrue(result.succeeded, result.stderr)
            XCTAssertEqual(try String(contentsOf: trigger, encoding: .utf8), "1\n")
            let value = expected.map { "\($0 << 20) swappiness=0\n" } ?? ""
            XCTAssertEqual(try String(contentsOf: request, encoding: .utf8), value)
        }
        try run(0)
        try run(800, inactive: 160)
        try run(512, expected: 512)
        try run(2048, expected: 640)
        try run(8192, inactive: 8192, expected: 4096)
        try fm.createDirectory(at: other.deletingLastPathComponent(), withIntermediateDirectories: false)
        try Data("populated 1\n".utf8).write(to: other)
        try run(512)
        try Data("populated 0\n".utf8).write(to: other)
        try run(512, expected: 512)
    }
}
