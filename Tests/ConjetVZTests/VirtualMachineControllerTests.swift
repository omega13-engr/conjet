import ConjetCore
import Darwin
@testable import ConjetVZ
import XCTest

final class VirtualMachineControllerTests: XCTestCase {
    func testNativeControllerRejectsInvalidResourcesBeforeStartingVMM() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let paths = ConjetPaths(home: root)
        let store = VMImageStore(paths: paths)
        let controller = VirtualMachineController()
        let host = try ConjetHostCapacity.current(paths: paths, nativeDocker: true)
        for (key, flag, values) in [
            (\ConjetConfig.vmCPUs, "--cpu", [0, host.cpuCount + 1, Int.max]),
            (\.memoryMiB, "--memory", [0, 511, host.memoryMiB + 1, Int.max]),
            (\.diskGiB, "--disk", [0, 15, host.diskGiB + 1, Int.max])
        ] {
            for value in values {
                var config = ConjetConfig.nativeDockerDefault
                config[keyPath: key] = value
                XCTAssertThrowsError(try controller.startNativeDocker(config: config, store: store)) {
                    XCTAssertTrue(String(describing: $0).contains(flag))
                }
            }
        }
    }

    func testNativeBootRequirementsAreReportedIndividually() throws {
        let paths = ConjetPaths(home: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
        var config = ConjetConfig.nativeDockerDefault
        config.architecture = "x86_64"
        XCTAssertThrowsError(try config.validateHostCapacity(paths: paths)) {
            XCTAssertTrue(String(describing: $0).contains("ARM64"))
        }
        config.architecture = "aarch64"
        config.diskImagePath = "/custom"
        XCTAssertThrowsError(try config.validateHostCapacity(paths: paths)) {
            XCTAssertTrue(String(describing: $0).contains("packaged"))
        }
    }

    func testNativeCrashCleanupRemovesOnlyOwnedPrivateSessionDirectory() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? manager.removeItem(at: root) }
        let run = root.appendingPathComponent("run")
        let privateAttributes: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
        try manager.createDirectory(at: run, withIntermediateDirectories: true, attributes: privateAttributes)
        let session = run.appendingPathComponent("cn-lost")
        try manager.createDirectory(at: session, withIntermediateDirectories: false, attributes: privateAttributes)
        try Data("session metadata".utf8).write(to: session.appendingPathComponent("identity.json"))
        let symlink = run.appendingPathComponent("cn-link")
        try manager.createSymbolicLink(at: symlink, withDestinationURL: session)
        let publicSession = run.appendingPathComponent("cn-public")
        try manager.createDirectory(at: publicSession, withIntermediateDirectories: false,
                                    attributes: [.posixPermissions: 0o755])

        XCTAssertFalse(ManagedNativeDocker.reapLostSession(session, in: root))
        XCTAssertFalse(ManagedNativeDocker.reapLostSession(symlink, in: run))
        XCTAssertFalse(ManagedNativeDocker.reapLostSession(publicSession, in: run))
        XCTAssertTrue(ManagedNativeDocker.reapLostSession(session, in: run))
        XCTAssertFalse(manager.fileExists(atPath: session.path))
        XCTAssertEqual(try manager.destinationOfSymbolicLink(atPath: symlink.path), session.path)
        XCTAssertTrue(manager.fileExists(atPath: publicSession.path))
    }

    func testRetainedApplianceCleanupOnlyRemovesTheOwnedStaleSocket() throws {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("cjs-" + UUID().uuidString.prefix(8), isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: directory) }
        let path = directory.appendingPathComponent("d").path

        func bindListener() throws -> Int32 {
            let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
            guard fd >= 0 else { throw POSIXError(.EIO) }
            do {
                try withUnixSocketAddress(path: path) { address, length in
                    guard Darwin.bind(fd, address, length) == 0, chmod(path, 0o600) == 0,
                          Darwin.listen(fd, 16) == 0 else { throw POSIXError(.EIO) }
                }
                return fd
            } catch {
                Darwin.close(fd)
                throw error
            }
        }

        var fd = try bindListener()
        defer { if fd >= 0 { Darwin.close(fd) } }
        XCTAssertNil(RetainedApplianceSocket.capture(path: path, processID: Int32.max))
        let owned = try XCTUnwrap(RetainedApplianceSocket.capture(path: path, processID: getpid()))
        XCTAssertFalse(owned.removeIfStale())
        XCTAssertEqual(Darwin.close(fd), 0)
        fd = -1
        XCTAssertTrue(owned.removeIfStale())
        XCTAssertFalse(FileManager.default.fileExists(atPath: path))

        fd = try bindListener()
        let displaced = try XCTUnwrap(RetainedApplianceSocket.capture(path: path, processID: getpid()))
        XCTAssertEqual(Darwin.close(fd), 0)
        fd = -1
        XCTAssertEqual(Darwin.unlink(path), 0)
        let replacement = Data("created by another owner".utf8)
        try replacement.write(to: URL(fileURLWithPath: path))
        XCTAssertTrue(displaced.removeIfStale())
        XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: path)), replacement)
    }

    func testNetworkEnvironmentPreservesOverridesAndRejectsUnknownBackend() throws {
        let config = ConjetConfig(networkEgressMode: .host)
        XCTAssertEqual(try VirtualMachineController.networkEnvironment(config: config, environment: [:])["CONJET_NETWORK_EGRESS"], "host")
        let override = try VirtualMachineController.networkEnvironment(config: config, environment: ["CONJET_NETWORK_EGRESS": "vmnet", "PATH": "/bin"])
        XCTAssertEqual(override["CONJET_NETWORK_EGRESS"], "vmnet")
        XCTAssertEqual(override["PATH"], "/bin")
        XCTAssertThrowsError(try VirtualMachineController.networkEnvironment(config: config, environment: ["CONJET_NETWORK_EGRESS": "invalid"]))
        XCTAssertEqual(VirtualMachineController().networkStatus(config: config).vmNetworkMode, "unavailable")
    }

    func testRustMemoryPolicyForwardsProfileAndPreservesExplicitOverrides() {
        for (profile, idle, step) in [(ConjetMemoryProfile.performance, "2048", "1024"), (.balanced, "512", "512"), (.eco, "512", "256")] {
            let config = ConjetConfig(memoryMiB: 8192, vmBackend: .hvfExperimental, memoryProfile: profile)
            let environment = VirtualMachineController.rustMemoryEnvironment(config: config, environment: ["PATH": "/bin"])
            XCTAssertEqual(environment["CONJET_MEM_CORE_IDLE_TARGET_MIB"], idle)
            XCTAssertEqual(environment["CONJET_MEM_CORE_SERVICE_SHRINK_STEP_MIB"], step)
            XCTAssertEqual(environment["CONJET_MEM_CORE_IDLE_DWELL_MS"], "1")
            XCTAssertEqual(environment["PATH"], "/bin")
            let overridden = VirtualMachineController.rustMemoryEnvironment(
                config: config, environment: ["CONJET_MEM_CORE_IDLE_TARGET_MIB": "768"]
            )
            XCTAssertEqual(overridden["CONJET_MEM_CORE_IDLE_TARGET_MIB"], "768")
        }
    }

    func testControllerOmittedBackendDefaultsToHVF() throws {
        let root = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("conjet-vm-controller-backend-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let paths = ConjetPaths(home: root)
        try paths.ensureBaseDirectories()
        let store = VMImageStore(paths: paths)
        let controller = VirtualMachineController()

        let status = controller.status(store: store)
        XCTAssertEqual(status.backend, .hvfExperimental)

        let stopped = try controller.stop(store: store)
        XCTAssertEqual(stopped.backend, .hvfExperimental)
    }

    func testManagedHVFReadinessTimeoutDefaultsToFirstBootSafeWindow() {
        XCTAssertEqual(
            VirtualMachineController.managedHVFReadinessTimeoutSeconds(environment: [:]),
            600
        )
    }

    func testManagedHVFReadinessTimeoutCanBeOverriddenByEnvironment() {
        XCTAssertEqual(
            VirtualMachineController.managedHVFReadinessTimeoutSeconds(
                environment: ["CONJET_JETSTREAM_HVF_READINESS_TIMEOUT_SECONDS": "45"]
            ),
            45
        )
        XCTAssertEqual(
            VirtualMachineController.managedHVFReadinessTimeoutSeconds(
                environment: ["CONJET_HVF_READINESS_TIMEOUT_SECONDS": "75"]
            ),
            75
        )
    }

    func testManagedHVFReadinessTimeoutRejectsTooSmallOrInvalidOverrides() {
        XCTAssertEqual(
            VirtualMachineController.managedHVFReadinessTimeoutSeconds(
                environment: ["CONJET_JETSTREAM_HVF_READINESS_TIMEOUT_SECONDS": "20"]
            ),
            600
        )
        XCTAssertEqual(
            VirtualMachineController.managedHVFReadinessTimeoutSeconds(
                environment: ["CONJET_JETSTREAM_HVF_READINESS_TIMEOUT_SECONDS": "not-a-number"]
            ),
            600
        )
    }

    func testMemoryReclaimRunningStateIncludesManagedHVFRun() {
        XCTAssertTrue(
            VirtualMachineController.memoryReclaimVMIsRunning(
                hvfRunIsRunning: true,
                virtualizationState: nil
            )
        )
        XCTAssertTrue(
            VirtualMachineController.memoryReclaimVMIsRunning(
                hvfRunIsRunning: false,
                virtualizationState: .running
            )
        )
        XCTAssertFalse(
            VirtualMachineController.memoryReclaimVMIsRunning(
                hvfRunIsRunning: false,
                virtualizationState: .stopped
            )
        )
        XCTAssertFalse(
            VirtualMachineController.memoryReclaimVMIsRunning(
                hvfRunIsRunning: false,
                virtualizationState: nil
            )
        )
    }

    func testRustMemorySocketsUseDockerSiblingWhenPathFits() {
        let dockerSocketPath = "/tmp/conjet-short/run/docker.sock"

        XCTAssertEqual(
            VirtualMachineController.rustMemorySocketPath(dockerSocketPath: dockerSocketPath),
            "/tmp/conjet-short/run/memory.sock"
        )
        XCTAssertEqual(
            VirtualMachineController.rustMemoryControlSocketPath(dockerSocketPath: dockerSocketPath),
            "/tmp/conjet-short/run/rust-memory-control.sock"
        )
    }

    func testRustMemorySocketsFallbackWhenSiblingPathExceedsUnixSocketLimit() {
        let longProfile = String(repeating: "nested-profile-segment-", count: 8)
        let dockerSocketPath = "/Volumes/ExternalSSD/dev_workspace/tmp/\(longProfile)/run/docker.sock"
        let memorySocketPath = VirtualMachineController.rustMemorySocketPath(dockerSocketPath: dockerSocketPath)
        let controlSocketPath = VirtualMachineController.rustMemoryControlSocketPath(dockerSocketPath: dockerSocketPath)

        XCTAssertTrue(memorySocketPath.hasPrefix("/tmp/conjet-"))
        XCTAssertTrue(memorySocketPath.hasSuffix("/memory.sock"))
        XCTAssertTrue(memorySocketPath.utf8CString.count <= 104)
        XCTAssertTrue(controlSocketPath.hasPrefix("/tmp/conjet-"))
        XCTAssertTrue(controlSocketPath.hasSuffix("/rust-memory-control.sock"))
        XCTAssertTrue(controlSocketPath.utf8CString.count <= 104)
        XCTAssertEqual(
            URL(fileURLWithPath: memorySocketPath).deletingLastPathComponent().path,
            URL(fileURLWithPath: controlSocketPath).deletingLastPathComponent().path
        )
    }

    func testRustVMMRunCapturesFailedStartupDiagnosticAndStopsAfterExit() throws {
        let root = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("conjet-rust-vmm-run-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        let stdout = root.appendingPathComponent("jetstream.stdout.log").path
        let stderr = root.appendingPathComponent("jetstream.stderr.log").path
        let run = try ConjetCoreRustVMMRun(
            executable: "/bin/sh",
            arguments: ["-c", "echo 'Error: HVF VM creation failed' >&2; exit 7"],
            stdoutPath: stdout,
            stderrPath: stderr
        )

        try run.start()
        let deadline = Date().addingTimeInterval(5)
        while run.resultSnapshot() == nil && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.05)
        }

        XCTAssertTrue(run.stop(timeoutSeconds: 5))
        let result = try XCTUnwrap(run.resultSnapshot())
        XCTAssertEqual(result.exitCode, 7)
        XCTAssertTrue(result.message.contains("HVF VM creation failed"), result.message)
    }

}
