import ConjetCore
import XCTest

@testable import ConjetVZ

final class QEMULaunchTests: XCTestCase {
    private func profile(cpus: Int = 2, memory: Int = 4096) -> ConjetConfig {
        ConjetConfig(
            vmCPUs: cpus, memoryMiB: memory, architecture: "x86_64",
            vmBackend: .qemu, qemuAccelerator: .hybrid
        )
    }

    func testStockRequiresOptInEvenWhenEarlierOnPATH() throws {
        var config = profile()
        config.qemuAccelerator = .tcg
        let stock = "/system/qemu-system-x86_64"
        let custom = "/tools/conjet-qemu-system-x86_64"
        func resolve(_ paths: Set<String>) throws -> QEMULaunch {
            try QEMULaunch.resolve(config: config, searchPath: "/system:/tools", executable: paths.contains)
        }
        XCTAssertEqual(try resolve([stock, custom]).emulator, "conjet-qemu-system-x86_64")
        XCTAssertThrowsError(try resolve([stock])) { error in
            XCTAssertTrue(String(describing: error).contains("brew install omega13-engr/conjet/conjet-qemu"))
            XCTAssertTrue(String(describing: error).contains("--qemu-accel stock"))
        }
        config.qemuAccelerator = .stock
        let launch = try resolve([stock, custom])
        XCTAssertEqual(launch.emulator, "qemu-system-x86_64")
        XCTAssertFalse(launch.usesDarwinReclaim(effective: .tcg))
        XCTAssertThrowsError(try resolve([custom]))
    }

    func testTCGDefaultsKeepDarwinReclamationAndNeverProbeHybrid() throws {
        var config = profile(cpus: 1)
        config.qemuAccelerator = .tcg
        let launch = try QEMULaunch.resolve(
            config: config, searchPath: "/tools",
            hostSupported: {
                XCTFail()
                return false
            },
            probe: { _, _ in
                XCTFail()
                return false
            }, executable: { _ in true }
        )
        XCTAssertTrue(launch.usesDarwinReclaim(effective: .tcg))
        XCTAssertFalse(launch.usesHybrid)
        XCTAssertNil(launch.fallbackReason)
        XCTAssertEqual(
            launch.command(cpus: 1),
            "conjet-qemu-system-x86_64 -accel tcg,thread=single,tb-size=128 "
                + "-device virtio-balloon-pci,free-page-reporting=on,deflate-on-oom=on"
        )
        XCTAssertTrue(launch.command(cpus: 2).contains("tcg,thread=multi,tb-size=192"))
    }

    func testHybridUsesMTTCGEvenForOneVCPUAndKeepsBalloonReporting() throws {
        for config in [profile(cpus: 1), profile(cpus: 8, memory: 30 * 1024)] {
            let launch = try QEMULaunch.resolve(
                config: config, searchPath: "/tools with spaces", hostSupported: { true },
                probe: { emulator, path in
                    XCTAssertEqual(emulator, "qemu-system-x86_64.hybrid")
                    XCTAssertEqual(path, "/tools with spaces")
                    return true
                }, executable: { _ in true }
            )
            XCTAssertFalse(launch.usesDarwinReclaim(effective: nil))
            XCTAssertFalse(launch.usesDarwinReclaim(effective: .tcg))
            XCTAssertTrue(launch.usesDarwinReclaim(effective: .hybrid))
            XCTAssertTrue(launch.usesHybrid)
            XCTAssertNil(launch.fallbackReason)
            XCTAssertEqual(
                launch.command(cpus: config.effectiveVMCPUs),
                "qemu-system-x86_64.hybrid -accel tcg,thread=multi,tb-size=128,hybrid=on -cpu Nehalem "
                    + "-device virtio-balloon-pci,free-page-reporting=on,deflate-on-oom=on"
            )
        }
    }

    private func provisioning(_ config: ConjetConfig, root: URL, probe: Bool = true) throws -> [[String: Any]] {
        let launch = try QEMULaunch.resolve(
            config: config, searchPath: "/tools", hostSupported: { true },
            probe: { _, _ in probe }, executable: { _ in true }
        )
        let data = try ManagedQEMUDocker.configuration(
            paths: ConjetPaths(home: root), config: config, image: ManagedQEMUDocker.imageURL,
            usesHybrid: launch.usesHybrid
        )
        let spec = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        return try XCTUnwrap(spec["provision"] as? [[String: Any]])
    }

    func testHybridGuestInitBeforeDockerRestoreRespectsOverrides() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? fm.removeItem(at: root) }
        var tcg = profile()
        tcg.qemuAccelerator = .tcg
        let regular = try [provisioning(tcg, root: root), provisioning(profile(), root: root, probe: false)]
        for steps in regular {
            XCTAssertEqual(steps.compactMap { $0["mode"] as? String }, ["dependency", "system"])
            XCTAssertFalse(steps.contains { ($0["script"] as? String)?.contains("--init") == true })
        }
        let steps = try provisioning(profile(), root: root)
        XCTAssertEqual(steps.compactMap { $0["mode"] as? String }, ["boot", "dependency", "system"])
        let script = try XCTUnwrap(steps.first?["script"] as? String)
        let stock = "/usr/bin/dockerd -H fd:// --containerd=/run/containerd/containerd.sock"
        let unit = root.appendingPathComponent("docker.service")
        let config = root.appendingPathComponent("daemon.json")
        let output = root.appendingPathComponent("docker.service.d/90-conjet-init.conf")
        let isolated =
            script
            .replacingOccurrences(of: "/usr/libexec/docker/docker-init", with: #""$1""#)
            .replacingOccurrences(of: "/usr/lib/systemd/system/docker.service", with: #""$2""#)
            .replacingOccurrences(of: "/etc/docker/daemon.json", with: #""$3""#)
            .replacingOccurrences(of: "/run/systemd/system/docker.service.d", with: #""$4""#)
        let stub = #"""
            fragment="$6"
            dropins="$5"
            systemctl() {
                case "$*" in
                    "show -p FragmentPath --value docker.service") echo "$fragment" ;;
                    "show -p DropInPaths --value docker.service") echo "$dropins" ;;
                    daemon-reload) echo reloaded ;;
                    *) echo unexpected >&2; return 1 ;;
                esac
            }
            """#
        enum Service {
            case stock, customStart, dropIn, replacement, missingInit, writeFailure
        }
        func check(_ expected: Bool, json: String? = nil, service: Service = .stock) throws {
            let source = "[Service]\nExecStart=" + stock + (service == .customStart ? " --debug" : "") + "\n"
            try Data(source.utf8).write(to: unit)
            if let json { try Data(json.utf8).write(to: config) }
            let inject = service == .writeFailure ? "printf() { return 1; }\n" : ""
            let helper = service == .missingInit ? root.appendingPathComponent("absent").path : "/bin/sh"
            let dir = output.deletingLastPathComponent()
            let args = [
                "-ec", stub + "\n" + inject + isolated, "test", helper, unit.path, config.path, dir.path,
                service == .dropIn ? "custom.conf" : "", service == .replacement ? "custom.service" : unit.path,
            ]
            let result = try ProcessRunner.run("/bin/sh", args, timeoutSeconds: 2)
            XCTAssertTrue(result.succeeded, result.stderr)
            let warning = "Conjet: could not configure guest Docker signal forwarding\n"
            XCTAssertEqual(result.stderr, service == .writeFailure ? warning : "")
            XCTAssertEqual(result.stdout, expected ? "reloaded\n" : "")
            XCTAssertEqual(try Data(contentsOf: unit), Data(source.utf8))
            if let json {
                XCTAssertEqual(try Data(contentsOf: config), Data(json.utf8))
                try fm.removeItem(at: config)
            } else {
                XCTAssertFalse(fm.fileExists(atPath: config.path))
            }
            if expected {
                let contents = "[Service]\nExecStart=\nExecStart=\(stock) --init\n"
                XCTAssertEqual(try Data(contentsOf: output), Data(contents.utf8))
                try fm.removeItem(at: output)
            } else {
                XCTAssertFalse(fm.fileExists(atPath: output.path))
            }
            if fm.fileExists(atPath: dir.path) {
                XCTAssertTrue(try fm.contentsOfDirectory(atPath: dir.path).isEmpty)
            }
        }
        try check(true)
        try check(true, json: #"{"debug":false}"#)
        try check(false, json: #"{"init":true}"#)
        try check(false, json: #"{"init":false}"#)
        try check(false, json: #"{"init-path":"/opt/custom-init"}"#)
        try check(false, json: "[]")
        try check(false, service: .dropIn)
        try check(false, service: .customStart)
        try check(false, service: .replacement)
        try check(false, service: .missingInit)
        try check(false, service: .writeFailure)
    }

    func testCorePageReportingMatchesHybridProvisioningAndRespectsOverrides() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: root) }
        let path = "/proc/sys/vm/percpu_pagelist_high_fraction"
        let orderPath = "/sys/module/page_reporting/parameters/page_reporting_order"
        func provision(_ config: ConjetConfig, probe: Bool = true) throws -> String {
            let steps = try provisioning(config, root: root, probe: probe)
            return try XCTUnwrap(steps.first { $0["mode"] as? String == "system" }?["script"] as? String)
        }
        var tcg = profile()
        tcg.qemuAccelerator = .tcg
        let regularScripts = try [provision(tcg), provision(profile(), probe: false)]
        for script in regularScripts {
            XCTAssertFalse(script.contains(path))
            XCTAssertFalse(script.contains(orderPath))
        }

        let file = root.appendingPathComponent("fraction")
        let order = root.appendingPathComponent("order")
        for (memory, fraction) in [(2048, 256), (4096, 512), (8192, 1024)] {
            let script = try provision(profile(memory: memory))
            let start = try XCTUnwrap(script.range(of: "systemctl start docker"))
            let prefix = String(script[..<start.lowerBound])
            let reporting = ManagedQEMUDocker.pageReportingScript(memoryMiB: memory)
            XCTAssertTrue(prefix.contains(reporting))
            let isolated = reporting.replacingOccurrences(of: path, with: #""$1""#)
                .replacingOccurrences(of: orderPath, with: #""$2""#)
            func apply(rejectWrite: Bool = false, rejectOrder: Bool = false) throws {
                var setup = rejectWrite ? "printf() { return 1; }\n" : ""
                if rejectOrder {
                    setup = "printf() { [ \"$1\" != '2\\n' ] && command printf \"$@\"; }\n"
                }
                let result = try ProcessRunner.run(
                    "/bin/sh", ["-ec", setup + isolated, "test", file.path, order.path], timeoutSeconds: 1
                )
                XCTAssertTrue(result.succeeded, result.stderr)
                XCTAssertEqual(result.stderr.contains("could not tune guest page lists"), rejectWrite)
                XCTAssertEqual(result.stderr.contains("could not tune guest page reporting"), rejectOrder)
            }
            try apply()
            XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
            let policies = [("64\n", "9", "9"), ("0\n", "9", "2"), ("0", "5", "5"), ("0", "3", "3")]
            for (value, initial, expected) in policies {
                try value.write(to: file, atomically: true, encoding: .utf8)
                try (initial + "\n").write(to: order, atomically: true, encoding: .utf8)
                try apply()
                let actual = try String(contentsOf: file, encoding: .utf8)
                XCTAssertEqual(actual, value == "64\n" ? value : "\(fraction)\n")
                XCTAssertEqual(try String(contentsOf: order, encoding: .utf8), expected + "\n")
            }
            try FileManager.default.removeItem(at: order)
            try "0\n".write(to: file, atomically: true, encoding: .utf8)
            try apply()
            XCTAssertFalse(FileManager.default.fileExists(atPath: order.path))
            XCTAssertEqual(try String(contentsOf: file, encoding: .utf8), "\(fraction)\n")
            try "0\n".write(to: file, atomically: true, encoding: .utf8)
            try "9\n".write(to: order, atomically: true, encoding: .utf8)
            try apply(rejectWrite: true)
            XCTAssertEqual(try String(contentsOf: order, encoding: .utf8), "9\n")
            try "0\n".write(to: file, atomically: true, encoding: .utf8)
            try apply(rejectOrder: true)
            XCTAssertEqual(try String(contentsOf: file, encoding: .utf8), "\(fraction)\n")
            try FileManager.default.removeItem(at: file)
        }
    }

    func testProbeRequiresPatchedEngineAndBothQMPAcknowledgements() {
        let greeting = #"{"QMP":{"version":{"package":"Conjet-Hybrid-4"}}}"#
        let caps = #"{"return":{},"id":"caps"}"#
        let quit = #"{"return":{},"id":"quit"}"#
        let shutdown = #"{"event":"SHUTDOWN"}"#
        let response = [greeting, caps, shutdown, quit].joined(separator: "\r\n")
        XCTAssertTrue(QEMULaunch.supportsHybrid(response))
        for previous in ["", "Conjet-Hybrid-3"] {
            let old = response.replacingOccurrences(of: "Conjet-Hybrid-4", with: previous)
            XCTAssertFalse(QEMULaunch.supportsHybrid(old))
        }
        XCTAssertFalse(QEMULaunch.supportsHybrid(response.replacingOccurrences(of: quit, with: caps)))
        XCTAssertFalse(QEMULaunch.supportsHybrid(response.replacingOccurrences(of: caps, with: #"{"error":{}}"#)))
        XCTAssertFalse(QEMULaunch.supportsHybrid("malformed\n" + response))
    }

    func testUnavailableHostOrOversizedProfileFallsBackBeforeProbing() throws {
        for (config, supported, reason) in [
            (profile(cpus: 9), true, "8 vCPUs"),
            (profile(memory: 30 * 1024 + 1), true, "30 GiB"),
            (profile(), false, "Hypervisor.framework"),
        ] {
            let launch = try QEMULaunch.resolve(
                config: config, searchPath: "/tools", hostSupported: { supported },
                probe: { _, _ in
                    XCTFail()
                    return false
                }, executable: { _ in true }
            )
            XCTAssertTrue(launch.usesDarwinReclaim(effective: .tcg))
            XCTAssertTrue(try XCTUnwrap(launch.fallbackReason).contains(reason))
            XCTAssertFalse(launch.command(cpus: config.effectiveVMCPUs).contains("hybrid"))
        }
    }

    func testMissingOrBrokenHybridUsesStockWithoutChangingCPUModel() throws {
        for installed in [false, true] {
            let launch = try QEMULaunch.resolve(
                config: profile(), searchPath: "/tools", hostSupported: { true },
                probe: { emulator, _ in
                    XCTAssertTrue(installed)
                    XCTAssertEqual(emulator, "qemu-system-x86_64.hybrid")
                    return false
                },
                executable: { path in
                    path == "/tools/qemu-system-x86_64" || (installed && path == "/tools/qemu-system-x86_64.hybrid")
                }
            )
            XCTAssertFalse(launch.usesDarwinReclaim(effective: .tcg))
            XCTAssertFalse(launch.usesHybrid)
            XCTAssertNotNil(launch.fallbackReason)
            XCTAssertTrue(
                launch.command(cpus: 2).hasPrefix("qemu-system-x86_64 -accel tcg,thread=multi,tb-size=128 -device"))
        }
        XCTAssertThrowsError(
            try QEMULaunch.resolve(
                config: profile(), searchPath: "/tools", hostSupported: { true }, executable: { _ in false }
            )
        )
    }

    func testFailedGuestMappingRestoreStopsBoot() throws {
        let log = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: log) }
        for failure in ["restore", "remap"] {
            var boot = QEMUHybridBoot(cpus: 1)
            let line = "{\"msg\":\"qemu[stderr]: hvdbt: failed to \(failure) reported RAM\"}\n"
            try Data(line.utf8).write(to: log)
            XCTAssertThrowsError(try boot.observe(log: log))
        }
    }

    func testOnlyQEMUStderrCanConfirmHandoffAndMonitorFaultStopsBoot() throws {
        let log = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: log) }
        var boot = QEMUHybridBoot(cpus: 1)
        try Data("invalid\n{\"msg\":\"guest: hvdbt: the engine takes over\"}\n".utf8).write(to: log)
        let handle = try FileHandle(forWritingTo: log)
        defer { try? handle.close() }
        try handle.seekToEnd()
        try handle.write(contentsOf: Data("{\"msg\":\"qemu[stderr]: info: hvdbt: the eng".utf8))
        try boot.observe(log: log)
        XCTAssertNil(boot.status.effective)
        try handle.write(contentsOf: Data("ine takes over at rip 0x123\"}\n".utf8))
        try boot.observe(log: log)
        XCTAssertEqual(boot.status.effective, .hybrid)
        try handle.write(contentsOf: Data("{\"msg\":\"qemu[stderr]: hvdbt: monitor fault: esr\"}\n".utf8))
        XCTAssertThrowsError(try boot.observe(log: log)) { error in
            XCTAssertTrue(String(describing: error).contains("--qemu-accel tcg"))
        }
    }

    func testEveryVCPUHasToJoinAndReclaimHasItsOwnEvidence() throws {
        let log = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: log) }
        var boot = QEMUHybridBoot(cpus: 3)
        let lines = [
            "the engine takes over", "vCPU 2 joins at rip 0x123", "vCPU 2 joins", "vCPU 4 joins",
            "vCPU 1 joins at rip 0x456", "reclaimed reported RAM",
        ]
        for index in lines.indices {
            let records = lines[...index].map { "{\"msg\":\"qemu[stderr]: info: hvdbt: \($0)\"}\n" }.joined()
            try Data(records.utf8).write(to: log)
            try boot.observe(log: log)
            XCTAssertEqual(boot.status.effective, index >= 4 ? .hybrid : nil)
            XCTAssertEqual(boot.observedReclaim, index == 5)
        }
    }

    func testInProcessTCGFallbackIsReportedAndSymlinkIsIgnored() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let file = root.appendingPathComponent("log")
        let alias = root.appendingPathComponent("alias")
        let line = "{\"msg\":\"qemu[stderr]: qemu-system-x86_64: hvdbt: the engine would not start: staying on TCG\"}\n"
        try Data(line.utf8).write(to: file)
        try FileManager.default.createSymbolicLink(at: alias, withDestinationURL: file)
        var boot = QEMUHybridBoot(cpus: 2)
        try boot.observe(log: alias)
        XCTAssertNil(boot.status.effective)
        try boot.observe(log: file)
        XCTAssertEqual(boot.status.requested, .hybrid)
        XCTAssertEqual(boot.status.effective, .tcg)
    }
}
