import ConjetCore
import Darwin
@testable import ConjetVZ
import XCTest

final class VirtualMachineControllerTests: XCTestCase {
    func testProjectBindTransportNeverInterpolatesProfileSyntax() {
        var config = ConjetConfig.nativeDockerDefault
        let paths = ConjetPaths(home: URL(fileURLWithPath: "/tmp/safe-home"))
        let command = QEMUProjectBinds.transport(paths, config)
        XCTAssertTrue(command.contains("name=conjet.bind.0"))
        XCTAssertTrue(command.contains("server=on,wait=off"))
        XCTAssertFalse(command.contains("/Users/"))
        for path in ["/tmp/two words", "/tmp/with,comma", "/tmp/\"quoted\"", "/tmp/$HOME",
                     "/tmp/" + String(repeating: "x", count: 100)] {
            let other = ConjetPaths(home: URL(fileURLWithPath: path))
            XCTAssertEqual(QEMUProjectBinds.transport(other, config), "")
        }
        config.enableHostMounts = false
        XCTAssertEqual(QEMUProjectBinds.transport(paths, config), "")
    }

    func testNativeDirectoryUsesPhysicalSocketPath() throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try manager.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? manager.removeItem(at: directory) }
        let alias = directory.appendingPathComponent("alias")
        try manager.createSymbolicLink(at: alias, withDestinationURL: directory)
        let resolved = try ManagedNativeDocker.canonicalDirectory(alias)
        let physical = try XCTUnwrap(realpath(directory.path, nil))
        defer { free(physical) }
        XCTAssertEqual(resolved.path, String(cString: physical))
    }

    func testQEMUUsesSeparateDiskVerifiedImageAndPrivateDockerSocket() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let paths = ConjetPaths(home: root)
        try paths.ensureBaseDirectories()
        var config = ConjetConfig.nativeDockerDefault
        try config.selectVM(backend: .qemu)
        try config.validateHostCapacity(paths: paths)
        let location = try ManagedQEMUDocker.imageLocation(paths: paths)
        XCTAssertTrue(location.hasPrefix("https://github.com/abiosoft/colima-core/releases/download/"))
        let data = try ManagedQEMUDocker.configuration(paths: paths, config: config, image: location)
        let spec = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(spec["arch"] as? String, "x86_64")
        XCTAssertEqual(spec["vmType"] as? String, "qemu")
        XCTAssertEqual(spec["memory"] as? String, "2048MiB")
        XCTAssertEqual((spec["mounts"] as? [Any])?.count, 0)
        XCTAssertEqual((spec["ssh"] as? [String: Bool])?["loadDotSSHPubKeys"], false)
        XCTAssertEqual((spec["ssh"] as? [String: Bool])?["forwardAgent"], false)
        XCTAssertEqual((spec["images"] as? [[String: String]])?.first?["digest"], "sha256:" + ManagedQEMUDocker.imageSHA256)
        XCTAssertEqual((spec["portForwards"] as? [[String: String]])?.first?["hostSocket"],
                       paths.runDirectory.appendingPathComponent("q.sock").path)
        config.enableHostMounts = false
        XCTAssertEqual(QEMUProjectBinds.backend(paths, config), paths.dockerSocket)
        let status = VirtualMachineController().status(store: VMImageStore(paths: paths), backend: .qemu)
        XCTAssertEqual(status.backend, .qemu)
        XCTAssertEqual(status.state, .stopped)
        XCTAssertEqual(status.dataDiskPath, paths.vmDirectory.appendingPathComponent("qemu/x/disk").path)
        XCTAssertEqual(status.serialLogPath, paths.qemuInstance.appendingPathComponent("serial.log").path)
        try Data("unverified".utf8).write(to: paths.vmDirectory.appendingPathComponent(ManagedQEMUDocker.imageName))
        XCTAssertThrowsError(try ManagedQEMUDocker.imageLocation(paths: paths))
        config.runtime = "oci-direct"
        XCTAssertThrowsError(try config.validateHostCapacity(paths: paths))
    }

    func testQEMUResidentMemoryRequiresTheExpectedProcessParent() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? manager.removeItem(at: root) }
        try manager.createDirectory(at: root, withIntermediateDirectories: true)
        let file = root.appendingPathComponent("qemu.pid")
        XCTAssertNil(ManagedQEMUDocker.residentMiB(pidFile: file, hostAgent: getppid()))
        try Data("\(getpid())\n".utf8).write(to: file)
        XCTAssertGreaterThan(try XCTUnwrap(ManagedQEMUDocker.residentMiB(pidFile: file, hostAgent: getppid())), 0)
        XCTAssertNil(ManagedQEMUDocker.residentMiB(pidFile: file, hostAgent: getpid()))
        let link = root.appendingPathComponent("alias")
        try manager.createSymbolicLink(at: link, withDestinationURL: file)
        XCTAssertNil(ManagedQEMUDocker.residentMiB(pidFile: link, hostAgent: getppid()))
        try Data("123\n456".utf8).write(to: file)
        XCTAssertNil(ManagedQEMUDocker.residentMiB(pidFile: file, hostAgent: getppid()))
    }

    func testQEMUDiskRejectsAliasesAndSharedWritesBeforeRestart() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? manager.removeItem(at: root) }
        let paths = ConjetPaths(home: root)
        try manager.createDirectory(at: paths.qemuInstance, withIntermediateDirectories: true)
        XCTAssertFalse(try ManagedQEMUDocker.hasDisk(paths: paths))
        let other = root.appendingPathComponent("other")
        try Data("other".utf8).write(to: other)
        try manager.createSymbolicLink(at: paths.qemuDisk, withDestinationURL: other)
        XCTAssertThrowsError(try ManagedQEMUDocker.hasDisk(paths: paths))
        try manager.removeItem(at: paths.qemuDisk)
        try manager.linkItem(at: other, to: paths.qemuDisk)
        XCTAssertThrowsError(try ManagedQEMUDocker.hasDisk(paths: paths))
        try manager.removeItem(at: paths.qemuDisk)
        try Data("disk".utf8).write(to: paths.qemuDisk)
        try manager.setAttributes([.posixPermissions: 0o660], ofItemAtPath: paths.qemuDisk.path)
        XCTAssertThrowsError(try ManagedQEMUDocker.hasDisk(paths: paths))
        try manager.setAttributes([.posixPermissions: 0o600], ofItemAtPath: paths.qemuDisk.path)
        XCTAssertTrue(try ManagedQEMUDocker.hasDisk(paths: paths))
        XCTAssertEqual(try Data(contentsOf: other), Data("other".utf8))
    }

    func testQEMUAuthorizesOnlyTheSelectedDirectoryAndPreservesReadOnlyAliases() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? manager.removeItem(at: root) }
        let paths = ConjetPaths(home: root)
        try paths.ensureBaseDirectories()
        var config = ConjetConfig.nativeDockerDefault
        try config.selectVM(backend: .qemu)
        let selected = root.appendingPathComponent("shared folder")
        try manager.createDirectory(at: selected, withIntermediateDirectories: false)
        config.sharedDirectories = [ConjetSharedDirectory(path: selected.path, readOnly: true)]
        let physical = try ManagedNativeDocker.canonicalDirectory(selected).path
        let normalized = try config.sharedDirectories[0].validated().path
        let data = try ManagedQEMUDocker.configuration(paths: paths, config: config, image: ManagedQEMUDocker.imageURL)
        let spec = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let mounts = try XCTUnwrap(spec["mounts"] as? [[String: Any]])
        XCTAssertEqual(Set(mounts.compactMap { $0["mountPoint"] as? String }), Set([normalized, physical]))
        XCTAssertTrue(mounts.allSatisfy { $0["writable"] as? Bool == false && $0["location"] as? String == physical })
        for invalid in ["unsafe,option", "{{.User}}"] {
            let url = root.appendingPathComponent(invalid)
            try manager.createDirectory(at: url, withIntermediateDirectories: false)
            config.sharedDirectories = [ConjetSharedDirectory(path: url.path, readOnly: true)]
            XCTAssertThrowsError(try ManagedQEMUDocker.configuration(paths: paths, config: config, image: ManagedQEMUDocker.imageURL))
        }
        config.ssh.enabled = false
        XCTAssertThrowsError(try ManagedQEMUDocker.shellArguments(paths: paths, config: config, command: ["true"]))
        let network = VirtualMachineController().networkStatus(config: config)
        XCTAssertEqual(network.proxyEngine, "lima")
        XCTAssertEqual(network.eventWatcherState, "stopped")
    }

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
