@testable import ConjetCore
import XCTest

final class ConfigTests: XCTestCase {
    func testPrivateRunDirectoryAfterUpgrade() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? manager.removeItem(at: root) }
        let paths = ConjetPaths(home: root)
        try paths.ensureBaseDirectories()
        let run = paths.runDirectory.path
        XCTAssertEqual(try manager.attributesOfItem(atPath: run)[.posixPermissions] as? Int, 0o700)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: run)
        try paths.ensureBaseDirectories()
        XCTAssertEqual(try manager.attributesOfItem(atPath: run)[.posixPermissions] as? Int, 0o700)
    }

    func testRejectsSymlinkRunDirectoryWithoutChangingTarget() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? manager.removeItem(at: root) }
        let paths = ConjetPaths(home: root)
        let target = root.appendingPathComponent("other")
        try manager.createDirectory(at: target, withIntermediateDirectories: true)
        try manager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: target.path)
        try manager.createSymbolicLink(at: paths.runDirectory, withDestinationURL: target)
        XCTAssertThrowsError(try paths.ensureBaseDirectories())
        XCTAssertEqual(try manager.attributesOfItem(atPath: target.path)[.posixPermissions] as? Int, 0o755)
    }

    func testPackagedNativeDefaultDoesNotDependOnBootAssetAvailability() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        XCTAssertFalse(ConjetConfig.toolsSelectNativeDocker(root))

        let assets = root.appendingPathComponent("ConjetCoreVMM/NativeCore")
        try FileManager.default.createDirectory(at: assets, withIntermediateDirectories: true)
        XCTAssertTrue(ConjetConfig.toolsSelectNativeDocker(root))

        try FileManager.default.removeItem(at: assets)
        try Data().write(to: root.appendingPathComponent("native-docker-default"))
        XCTAssertTrue(ConjetConfig.toolsSelectNativeDocker(root))
    }

    func testPackagedNativeDockerDefaultsOnlyForFreshProfiles() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let paths = ConjetPaths(home: root)
        try paths.ensureBaseDirectories()

        let fresh = ConjetConfig.freshProfileConfig(paths: paths, packagedNativeDocker: true)
        XCTAssertEqual(fresh.containerRuntime, .nativeDocker)
        XCTAssertEqual(fresh.effectiveVMCPUs, 2)
        XCTAssertEqual(fresh.effectiveMemoryMiB, 2048)
        XCTAssertEqual(fresh.diskGiB, 16)
        XCTAssertFalse(fresh.ssh.enabled)
        XCTAssertEqual(ConjetConfig.freshProfileConfig(paths: paths, packagedNativeDocker: false), .default)

        try Data().write(to: paths.vmDirectory.appendingPathComponent(ConjetPaths.qemuImageName))
        XCTAssertEqual(ConjetConfig.freshProfileConfig(paths: paths, packagedNativeDocker: true), fresh)
        try Data().write(to: paths.vmManifest)
        XCTAssertEqual(ConjetConfig.freshProfileConfig(paths: paths, packagedNativeDocker: true), .default)
        XCTAssertEqual(try ConjetConfig.parseTOML("[vm]\nmemory_mib = 4096\n").containerRuntime, .docker)
        XCTAssertEqual(try ConjetConfig.parseTOML(fresh.renderTOML()), fresh)
    }

    func testNetworkEgressRoundTripsAndRejectsInvalidModes() throws {
        XCTAssertEqual(try ConjetConfig.parseTOML("").networkEgressMode, .host)
        for mode in ConjetNetworkEgressMode.allCases {
            let config = ConjetConfig(networkEgressMode: mode)
            XCTAssertEqual(try ConjetConfig.parseTOML(config.renderTOML()), config)
            let data = try ConjetJSON.encoder(pretty: false).encode(config)
            XCTAssertEqual(try ConjetJSON.decoder().decode(ConjetConfig.self, from: data), config)
        }
        XCTAssertThrowsError(try ConjetConfig.parseTOML("[network]\negress_mode = \"invalid\"\n"))
    }

    func testConfigRoundTrip() throws {
        let config = ConjetConfig(
            vmCPUs: 6,
            memoryMiB: 8192,
            vmProfile: .pulseFast,
            architecture: "x86_64",
            diskGiB: 120,
            diskImagePath: "/tmp/custom.raw.gz",
            kernelImagePath: "/tmp/Image",
            runtime: "docker",
            quietStopMinutes: 12,
            enableHostMounts: false,
            enableRemovableHostMounts: true,
            socketPath: "/tmp/conjet.sock",
            conjetCoreRepository: "omega13-engr/conjet",
            energyMode: .eco,
            memoryProfile: .eco,
            ssh: ConjetSSHPolicy(enabled: false, transport: "proxy-command", allowTCPFallback: false)
        )
        let parsed = try ConjetConfig.parseTOML(config.renderTOML())
        XCTAssertEqual(parsed, config)
    }

    func testInvalidMemoryIsRejected() throws {
        XCTAssertThrowsError(try ConjetConfig.parseTOML("[vm]\nmemory_mib = 128\n"))
    }

    func testInvalidConjetCoreRepositoryIsRejected() throws {
        XCTAssertThrowsError(try ConjetConfig.parseTOML("[images]\nconjet_core_repository = \"not-a-repo\"\n"))
    }

    func testDefaultProfileConfigurationMatchesProductionDefaults() throws {
        let config = ConjetConfig.default

        XCTAssertEqual(config.vmCPUs, 2)
        XCTAssertEqual(config.memoryMiB, 4096)
        XCTAssertEqual(config.vmProfile, .dockerCompatibility)
        XCTAssertEqual(config.effectiveVMCPUs, 2)
        XCTAssertEqual(config.effectiveMemoryMiB, 4096)
        XCTAssertEqual(config.architecture, "aarch64")
        XCTAssertEqual(config.diskGiB, 100)
        XCTAssertNil(config.diskImagePath)
        XCTAssertNil(config.kernelImagePath)
        XCTAssertEqual(config.runtime, "docker")
        XCTAssertEqual(config.vmBackend, .hvfExperimental)
        XCTAssertEqual(config.energyMode, .balanced)
        XCTAssertEqual(config.memoryProfile, .balanced)
        XCTAssertEqual(config.networkBridgeEngine, .conjetNetdC)
        XCTAssertTrue(config.ssh.enabled)
        XCTAssertEqual(config.ssh.transport, "proxy-command")
        XCTAssertTrue(config.enableHostMounts)
        XCTAssertFalse(config.enableRemovableHostMounts)
    }

    func testProfileMemoryBoundsUsePhysicalRAMAndPreserveMiBPrecision() {
        for host in [8192, 16_384, 32_768, 131_072] {
            let bounds = ConjetProfileMemoryBounds(hostMemoryMiB: host)
            XCTAssertEqual(bounds.minimumMiB, 512)
            XCTAssertEqual(bounds.minimumGiB, 1)
            XCTAssertTrue(bounds.isMaximumConstrainedByHost)
            XCTAssertEqual(bounds.maximumMiB, host)
            XCTAssertEqual(bounds.maximumGiB, host / 1024)
            XCTAssertEqual(bounds.clampedMiB(8191), 8191)
            XCTAssertEqual(bounds.clampedMiB(511), 512)
            XCTAssertEqual(bounds.miB(forGiB: Int.max), host)
            XCTAssertEqual(bounds.miB(forGiB: Int.min), 512)
        }
    }

    func testNativeResourceLimitsAreInclusiveAndHostSpecific() throws {
        var config = ConjetConfig.nativeDockerDefault
        for (cpus, memory, disk) in [(4, 8192, 80), (8, 16_384, 512), (24, 131_072, 2048)] {
            let host = ConjetHostCapacity(cpuCount: cpus, memoryMiB: memory, diskGiB: disk, minimumDiskGiB: 16)
            config.vmCPUs = cpus
            config.memoryMiB = memory
            config.diskGiB = disk
            try host.validate(config)
            for (key, flag) in [(\ConjetConfig.vmCPUs, "--cpu"), (\.memoryMiB, "--memory"), (\.diskGiB, "--disk")] {
                var invalid = config
                invalid[keyPath: key] += 1
                XCTAssertThrowsError(try host.validate(invalid)) {
                    XCTAssertTrue(String(describing: $0).contains(flag))
                }
            }
        }
    }

    func testNativeConfigurationRejectsOvercommitBeforeWritingAndAllowsCorrection() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let paths = ConjetPaths(home: root)
        let capacity = try ConjetHostCapacity.current(paths: paths, nativeDocker: true)
        XCTAssertEqual(capacity.memoryMiB, Int(ProcessInfo.processInfo.physicalMemory >> 20))
        XCTAssertLessThanOrEqual(capacity.cpuCount, ProcessInfo.processInfo.processorCount)
        XCTAssertGreaterThan(capacity.cpuCount, 0)
        let attributes = try FileManager.default.attributesOfFileSystem(forPath: root.deletingLastPathComponent().path)
        XCTAssertEqual(capacity.diskGiB, try XCTUnwrap(attributes[.systemSize] as? NSNumber).intValue >> 30)
        var config = ConjetConfig.nativeDockerDefault
        try config.save(paths: paths)
        let saved = try Data(contentsOf: paths.config)
        config.memoryMiB = capacity.memoryMiB + 1
        XCTAssertThrowsError(try config.save(paths: paths))
        XCTAssertEqual(try Data(contentsOf: paths.config), saved)
        // Profiles copied from a larger host must remain readable for repair.
        try config.renderTOML().write(to: paths.config, atomically: true, encoding: .utf8)
        var loaded = try ConjetConfig.loadOrCreate(paths: paths)
        loaded.memoryMiB = capacity.memoryMiB
        try loaded.save(paths: paths)
        XCTAssertEqual(try ConjetConfig.loadOrCreate(paths: paths), loaded)
    }

    func testNativeDiskGrowthSurvivesProfileRecreationAndRejectsShrinking() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let paths = ConjetPaths(home: root)
        try paths.ensureBaseDirectories()
        let image = paths.runDirectory.appendingPathComponent("native-data/volume.raw")
        try FileManager.default.createDirectory(at: image.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data().write(to: image)
        let file = try FileHandle(forWritingTo: image)
        try file.truncate(atOffset: 32 << 30)
        try file.close()
        let fresh = ConjetConfig.freshProfileConfig(paths: paths, packagedNativeDocker: true)
        XCTAssertEqual(fresh.diskGiB, 32)
        try fresh.validateHostCapacity(paths: paths)
        XCTAssertThrowsError(try ConjetConfig.nativeDockerDefault.save(paths: paths)) {
            XCTAssertTrue(String(describing: $0).contains("32 GiB"))
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: paths.config.path))

        let partial = "[vm]\nruntime = \"native-docker\"\n"
        XCTAssertEqual(try ConjetConfig.parseTOML(partial).diskGiB, 16)
        try partial.write(to: paths.config, atomically: true, encoding: .utf8)
        XCTAssertEqual(try ConjetConfig.loadOrCreate(paths: paths).diskGiB, 32)
        try (partial + "disk_gib = 48\n").write(to: paths.config, atomically: true, encoding: .utf8)
        XCTAssertEqual(try ConjetConfig.loadOrCreate(paths: paths).diskGiB, 48)
    }

    func testEnergyModeIsValidated() throws {
        let parsed = try ConjetConfig.parseTOML("[daemon]\nenergy_mode = \"performance\"\n")
        XCTAssertEqual(parsed.energyMode, .performance)
        XCTAssertThrowsError(try ConjetConfig.parseTOML("[daemon]\nenergy_mode = \"turbo\"\n"))
    }

    func testVMBackendIsValidatedAndRendered() throws {
        let parsed = try ConjetConfig.parseTOML("[vm]\nbackend = \"hvf\"\n")

        XCTAssertEqual(parsed.vmBackend, .hvfExperimental)
        XCTAssertTrue(parsed.renderTOML().contains("backend = \"hvf-experimental\""))
        XCTAssertThrowsError(try ConjetConfig.parseTOML("[vm]\nbackend = \"private-vmm\"\n"))
    }

    func testQEMUAndNativeDiskSizesAreIndependent() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let paths = ConjetPaths(home: root)
        try paths.ensureBaseDirectories()
        try FileManager.default.createDirectory(at: paths.qemuInstance, withIntermediateDirectories: true)
        var config = ConjetConfig.nativeDockerDefault
        try config.selectVM(backend: .qemu)
        config.selectExistingDisk(paths: paths)
        XCTAssertEqual(config.diskGiB, 16)
        try Data().write(to: paths.qemuDisk)
        let disk = try FileHandle(forWritingTo: paths.qemuDisk)
        defer { try? disk.close() }
        try disk.truncate(atOffset: 20 << 30)
        XCTAssertThrowsError(try config.save(paths: paths))
        try "[vm]\nbackend = \"qemu\"\n".write(to: paths.config, atomically: true, encoding: .utf8)
        XCTAssertEqual(try ConjetConfig.loadOrCreate(paths: paths).diskGiB, 20)
        config.selectExistingDisk(paths: paths)
        XCTAssertEqual(config.diskGiB, 20)
        try config.selectVM(backend: .hvfExperimental)
        config.selectExistingDisk(paths: paths)
        XCTAssertEqual(config.diskGiB, 16)
        try disk.truncate(atOffset: 8 << 30)
        try config.selectVM(backend: .qemu)
        config.selectExistingDisk(paths: paths)
        XCTAssertEqual(config.diskGiB, 8)
    }

    func testQEMUArchitectureAndBackendSelection() throws {
        for selection in ["architecture = \"x86_64\"", "backend = \"qemu\""] {
            let config = try ConjetConfig.parseTOML("[vm]\nruntime = \"native-docker\"\n\(selection)\n")
            XCTAssertEqual(config.vmBackend, .qemu)
            XCTAssertEqual(config.architecture, "x86_64")
            XCTAssertEqual(try ConjetConfig.parseTOML(config.renderTOML()), config)
            XCTAssertTrue(config.managesDockerVM)
        }
        var config = ConjetConfig.nativeDockerDefault
        try config.selectVM(architecture: "x86_64")
        XCTAssertEqual(config.vmBackend, .qemu)
        XCTAssertThrowsError(try config.selectVM(architecture: "x86_64", backend: .hvfExperimental))
        XCTAssertThrowsError(try config.selectVM(architecture: "aarch64", backend: .qemu))
        XCTAssertEqual(config.vmBackend, .qemu)
        try config.selectVM(backend: .hvfExperimental)
        XCTAssertEqual(config, .nativeDockerDefault)
    }

    func testQEMUAccelerationIsExplicitAndScopedToTheX86Profile() throws {
        let original = try ConjetConfig.parseTOML("[vm]\nbackend = \"qemu\"\n")
        XCTAssertEqual(original.qemuAccelerator, .tcg)
        var stock = original
        try stock.selectVM(qemuAccelerator: .stock)
        XCTAssertTrue(stock.requiresStoppedProfile(comparedTo: original))
        XCTAssertEqual(try ConjetConfig.parseTOML(stock.renderTOML()), stock)
        try stock.selectVM(architecture: "aarch64")
        XCTAssertEqual(stock.qemuAccelerator, .tcg)
        XCTAssertThrowsError(try stock.selectVM(qemuAccelerator: .stock))
        var config = original
        try config.selectVM(qemuAccelerator: .hybrid)
        XCTAssertTrue(config.requiresStoppedProfile(comparedTo: original))
        XCTAssertTrue(config.renderTOML().contains("qemu_accelerator = \"hybrid\""))
        XCTAssertEqual(try ConjetConfig.parseTOML(config.renderTOML()), config)
        try config.selectVM(architecture: "x86_64")
        XCTAssertEqual(config.qemuAccelerator, .hybrid)

        let data = try JSONEncoder().encode(config)
        XCTAssertEqual(try JSONDecoder().decode(ConjetConfig.self, from: data), config)
        var legacy = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        legacy.removeValue(forKey: "qemuAccelerator")
        let oldData = try JSONSerialization.data(withJSONObject: legacy)
        XCTAssertEqual(try JSONDecoder().decode(ConjetConfig.self, from: oldData), original)

        try config.selectVM(backend: .hvfExperimental)
        XCTAssertEqual(config.qemuAccelerator, .tcg)
        XCTAssertThrowsError(try config.selectVM(qemuAccelerator: .hybrid))
        XCTAssertThrowsError(try ConjetConfig.parseTOML("[vm]\nqemu_accelerator = \"hybrid\""))
        XCTAssertThrowsError(try ConjetConfig.parseTOML("[vm]\nbackend = \"qemu\"\nqemu_accelerator = \"other\""))
    }

    func testQEMUBackendLaneRequiresAnObservedHandoff() throws {
        let cases: [(ConjetQEMUAccelerator?, String)] = [
            (nil, "qemu-unconfirmed"), (.tcg, "qemu-tcg"), (.hybrid, "qemu-hybrid"),
        ]
        for (effective, lane) in cases {
            let acceleration = ConjetQEMUAccelerationStatus(requested: .hybrid, effective: effective, message: "test")
            let status = ConjetVMBackendSelectionStatus(selected: .qemu, active: .qemu, qemuAcceleration: acceleration)
            XCTAssertEqual(status.performanceLane, lane)
            XCTAssertEqual(status.message, acceleration.message)
            let runtime = VMRuntimeStatus(
                state: .running, backend: .qemu, qemuAcceleration: acceleration,
                configured: true, manifestPath: "/profile", message: "ready"
            )
            let data = try JSONEncoder().encode(runtime)
            XCTAssertEqual(try JSONDecoder().decode(VMRuntimeStatus.self, from: data).qemuAcceleration, acceleration)
        }
    }

    func testContainerRuntimeIsValidatedNormalizedAndRendered() throws {
        let direct = try ConjetConfig.parseTOML("[vm]\nruntime = \"direct-oci\"\n")

        XCTAssertEqual(direct.runtime, "oci-direct")
        XCTAssertEqual(direct.containerRuntime, .ociDirect)
        XCTAssertEqual(try direct.validatedContainerRuntime(), .ociDirect)
        XCTAssertTrue(direct.renderTOML().contains("runtime = \"oci-direct\""))

        let docker = try ConjetConfig.parseTOML("[vm]\nruntime = \"docker\"\n")
        XCTAssertEqual(docker.runtime, "docker")
        XCTAssertEqual(docker.containerRuntime, .docker)
        XCTAssertThrowsError(try ConjetConfig.parseTOML("[vm]\nruntime = \"containerd\"\n"))
    }

    func testVMProfileIsValidatedRenderedAndReportsEffectiveResources() throws {
        let parsed = try ConjetConfig.parseTOML("[vm]\nprofile = \"pulse-fast\"\ncpus = 8\nmemory_mib = 8192\n")

        XCTAssertEqual(parsed.vmProfile, .pulseFast)
        XCTAssertEqual(parsed.vmCPUs, 8)
        XCTAssertEqual(parsed.memoryMiB, 8192)
        XCTAssertEqual(parsed.effectiveVMCPUs, 1)
        XCTAssertEqual(parsed.effectiveMemoryMiB, 512)
        XCTAssertFalse(parsed.shouldAdvertiseBalloonDevice)
        XCTAssertTrue(parsed.renderTOML().contains("profile = \"pulse-fast\""))
        XCTAssertThrowsError(try ConjetConfig.parseTOML("[vm]\nprofile = \"full-send\"\n"))
    }

    func testVMBackendSelectionStatusReportsRestartAndHVFStartSupport() throws {
        let activeHVF = ConjetVMBackendSelectionStatus(selected: .hvfExperimental, active: .hvfExperimental)

        XCTAssertFalse(activeHVF.requiresCoreRestart)
        XCTAssertTrue(activeHVF.startSupported)
        XCTAssertFalse(activeHVF.appleVirtualMachineServiceExpected)
        XCTAssertEqual(activeHVF.performanceLane, "jetstream")
        XCTAssertEqual(activeHVF.selected.displayName, "Jetstream HVF")
        XCTAssertTrue(activeHVF.message.contains("Direct-kernel guest start"))
        XCTAssertNil(ConjetVMBackend.parse("vz"))
    }

    func testNoPolicyMemoryProfileProducesBoundedDemandPolicy() throws {
        let parsed = try ConjetConfig.parseTOML("[vm]\nmemory_profile = \"no-policy\"\nmemory_mib = 8192\n")
        XCTAssertEqual(parsed.memoryProfile, .noPolicy)
        XCTAssertEqual(parsed.memoryPolicy.recommendedMemoryMiB, 8192)
        XCTAssertFalse(parsed.memoryPolicy.lazyRuntimeServices)
        XCTAssertTrue(parsed.memoryPolicy.lazyNetworkHelpers)
        XCTAssertTrue(parsed.memoryPolicy.automaticIdleMemoryReclaim)
        XCTAssertEqual(parsed.memoryPolicy.idleMemoryReclaimTargetMiB, 512)
        XCTAssertTrue(parsed.memoryPolicy.dynamicMemoryEnabled)
        XCTAssertEqual(parsed.memoryPolicy.dynamicMemoryMinimumMiB, 512)
        XCTAssertEqual(parsed.memoryPolicy.dynamicMemoryShrinkCooldownSeconds, 0)
        XCTAssertThrowsError(try ConjetConfig.parseTOML("[vm]\nmemory_profile = \"tiny\"\n"))
    }

    func testMemoryProfilesUseBoundedDemandPolicies() throws {
        let noPolicy = ConjetConfig(memoryMiB: 8192, memoryProfile: .noPolicy).memoryPolicy
        let policy = ConjetConfig(memoryMiB: 8192, memoryProfile: .balanced).memoryPolicy

        XCTAssertTrue(policy.automaticIdleMemoryReclaim)
        XCTAssertEqual(noPolicy.idleMemoryReclaimTargetMiB, 512)
        XCTAssertEqual(policy.idleMemoryReclaimTargetMiB, 512)
        XCTAssertEqual(policy.reclaimIdleHelpersAfterSeconds, 0)
        XCTAssertEqual(policy.idleMemoryReclaimDwellSeconds, 0)
        XCTAssertTrue(policy.dynamicMemoryEnabled)
        XCTAssertEqual(policy.dynamicMemoryMinimumMiB, noPolicy.dynamicMemoryMinimumMiB)
        XCTAssertEqual(policy.dynamicMemoryHeadroomMiB, noPolicy.dynamicMemoryHeadroomMiB)
        XCTAssertEqual(policy.dynamicMemoryCacheAllowanceMiB, noPolicy.dynamicMemoryCacheAllowanceMiB)
        XCTAssertEqual(policy.dynamicMemoryShrinkCooldownSeconds, noPolicy.dynamicMemoryShrinkCooldownSeconds)
        XCTAssertEqual(policy.dynamicMemoryShrinkStepMiB, 512)
        XCTAssertEqual(ConjetConfig(memoryMiB: 8192, memoryProfile: .performance).memoryPolicy.dynamicMemoryMinimumMiB, noPolicy.dynamicMemoryMinimumMiB)
        XCTAssertEqual(ConjetConfig(memoryMiB: 8192, memoryProfile: .performance).memoryPolicy.idleMemoryReclaimTargetMiB, 2048)
        XCTAssertEqual(ConjetConfig(memoryMiB: 8192, memoryProfile: .performance).memoryPolicy.dynamicMemoryShrinkStepMiB, 1024)
        XCTAssertEqual(ConjetConfig(memoryMiB: 8192, memoryProfile: .eco).memoryPolicy.dynamicMemoryMinimumMiB, noPolicy.dynamicMemoryMinimumMiB)
        XCTAssertEqual(ConjetConfig(memoryMiB: 8192, memoryProfile: .eco).memoryPolicy.idleMemoryReclaimTargetMiB, 512)
        XCTAssertEqual(ConjetConfig(memoryMiB: 8192, memoryProfile: .eco).memoryPolicy.dynamicMemoryShrinkStepMiB, 256)
    }

    func testDynamicMemoryPolicyScalesWithConfiguredMemory() throws {
        let compact = ConjetConfig(memoryMiB: 4096, memoryProfile: .noPolicy).memoryPolicy
        XCTAssertEqual(compact.idleMemoryReclaimTargetMiB, 512)
        XCTAssertEqual(compact.dynamicMemoryMinimumMiB, 512)
        XCTAssertEqual(compact.dynamicMemoryBaseOverheadMiB, 0)
        XCTAssertEqual(compact.dynamicMemoryHeadroomMiB, 256)
        XCTAssertEqual(compact.dynamicMemoryCacheAllowanceMiB, 128)
        XCTAssertEqual(compact.dynamicMemoryShrinkCooldownSeconds, 0)
        XCTAssertEqual(compact.dynamicMemoryShrinkStepMiB, 512)

        let defaultSized = ConjetConfig(memoryMiB: 8192, memoryProfile: .noPolicy).memoryPolicy
        XCTAssertEqual(defaultSized.dynamicMemoryMinimumMiB, 512)
        XCTAssertEqual(defaultSized.dynamicMemoryBaseOverheadMiB, 0)
        XCTAssertEqual(defaultSized.dynamicMemoryHeadroomMiB, 256)
        XCTAssertEqual(defaultSized.dynamicMemoryCacheAllowanceMiB, 128)
        XCTAssertEqual(defaultSized.dynamicMemoryShrinkCooldownSeconds, 0)
        XCTAssertEqual(defaultSized.dynamicMemoryShrinkStepMiB, 512)

        let large = ConjetConfig(memoryMiB: 16_384, memoryProfile: .noPolicy).memoryPolicy
        XCTAssertEqual(large.idleMemoryReclaimTargetMiB, 512)
        XCTAssertEqual(large.dynamicMemoryMinimumMiB, 512)
        XCTAssertEqual(large.dynamicMemoryBaseOverheadMiB, 0)
        XCTAssertEqual(large.dynamicMemoryHeadroomMiB, 256)
        XCTAssertEqual(large.dynamicMemoryCacheAllowanceMiB, 128)
        XCTAssertEqual(large.dynamicMemoryShrinkCooldownSeconds, 0)
        XCTAssertEqual(large.dynamicMemoryShrinkStepMiB, 512)
    }

    func testMemorySizeParserUsesMiBForBareNumbersAndSupportsUnits() throws {
        XCTAssertEqual(try ConjetConfig.parseMemorySizeMiB("4096"), 4096)
        XCTAssertEqual(try ConjetConfig.parseMemorySizeMiB("4096M"), 4096)
        XCTAssertEqual(try ConjetConfig.parseMemorySizeMiB("4096MiB"), 4096)
        XCTAssertEqual(try ConjetConfig.parseMemorySizeMiB("4G"), 4096)
        XCTAssertEqual(try ConjetConfig.parseMemorySizeMiB("4GiB"), 4096)
        XCTAssertEqual(try ConjetConfig.parseMemorySizeMiB("512m"), 512)
        XCTAssertThrowsError(try ConjetConfig.parseMemorySizeMiB("128M"))
        XCTAssertThrowsError(try ConjetConfig.parseMemorySizeMiB("4T"))
        XCTAssertThrowsError(try ConjetConfig.parseMemorySizeMiB("memory"))
    }

    func testSSHPolicyIsValidated() throws {
        let parsed = try ConjetConfig.parseTOML("[ssh]\nenabled = false\ntransport = \"tcp\"\nallow_tcp_fallback = true\n")
        XCTAssertFalse(parsed.ssh.enabled)
        XCTAssertEqual(parsed.ssh.transport, "tcp")
        XCTAssertTrue(parsed.ssh.allowTCPFallback)
        XCTAssertThrowsError(try ConjetConfig.parseTOML("[ssh]\ntransport = \"lan\"\n"))
    }

    func testRemovableHostMountsAreExplicitOptIn() throws {
        XCTAssertFalse(ConjetConfig.default.enableRemovableHostMounts)

        let parsed = try ConjetConfig.parseTOML("[vm]\nenable_removable_host_mounts = true\n")
        XCTAssertTrue(parsed.enableRemovableHostMounts)
        XCTAssertTrue(parsed.renderTOML().contains("enable_removable_host_mounts = true"))
    }

    func testNamedProfilePathsAreIsolatedUnderProfilesDirectory() {
        let root = URL(fileURLWithPath: "/tmp/conjet-home", isDirectory: true)
        let paths = ConjetPaths(home: root, profileName: "work")

        XCTAssertEqual(paths.profileName, "work")
        XCTAssertEqual(paths.rootHome, root)
        XCTAssertEqual(paths.home.path, "/tmp/conjet-home/profiles/work")
        XCTAssertEqual(paths.socket.path, "/tmp/conjet-home/profiles/work/run/conjetd.sock")
        XCTAssertEqual(paths.dockerSocket.path, "/tmp/conjet-home/profiles/work/run/docker.sock")
    }

    func testDefaultProfileKeepsLegacyHomeLayout() {
        let root = URL(fileURLWithPath: "/tmp/conjet-home", isDirectory: true)
        let paths = ConjetPaths(home: root, profileName: "default")

        XCTAssertEqual(paths.profileName, "default")
        XCTAssertEqual(paths.home, root)
        XCTAssertEqual(paths.socket.path, "/tmp/conjet-home/run/conjetd.sock")
        XCTAssertEqual(paths.vmManifest.path, "/tmp/conjet-home/state/vm/manifest.json")
    }

    func testLongHomeUsesShortRuntimeSocketPaths() throws {
        let root = URL(
            fileURLWithPath: "/Volumes/ExternalSSD/dev_workspace/tmp/conjet-hvf-direct-kernel-docker-live-regression-home-with-long-path",
            isDirectory: true
        )
        let paths = ConjetPaths(home: root, profileName: "security-research-workload")

        XCTAssertEqual(
            paths.home.path,
            root.appendingPathComponent("profiles", isDirectory: true)
                .appendingPathComponent("security-research-workload", isDirectory: true)
                .path
        )
        XCTAssertTrue(paths.socket.path.hasPrefix("/tmp/conjet-"))
        XCTAssertTrue(paths.dockerSocket.path.hasPrefix("/tmp/conjet-"))
        XCTAssertEqual(paths.socket.lastPathComponent, "conjetd.sock")
        XCTAssertEqual(paths.dockerSocket.lastPathComponent, "docker.sock")
        XCTAssertLessThanOrEqual(paths.socket.path.utf8CString.count, 104)
        XCTAssertLessThanOrEqual(paths.dockerSocket.path.utf8CString.count, 104)

        let qaRoot = URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true)
            .appendingPathComponent("conjet-paths-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: qaRoot) }
        let isolatedPaths = ConjetPaths(home: qaRoot.appendingPathComponent(root.lastPathComponent), profileName: "security-research-workload")
        try isolatedPaths.ensureBaseDirectories()
        XCTAssertTrue(FileManager.default.fileExists(atPath: isolatedPaths.socket.deletingLastPathComponent().path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: isolatedPaths.dockerSocket.deletingLastPathComponent().path))
    }

    func testDefaultPathsRespectExplicitEnvironment() {
        let paths = ConjetPaths.default(environment: [
            "CONJET_HOME": "/tmp/conjet-env-home",
            "CONJET_PROFILE": "work"
        ])

        XCTAssertEqual(paths.profileName, "work")
        XCTAssertEqual(paths.rootHome.path, "/tmp/conjet-env-home")
        XCTAssertEqual(paths.home.path, "/tmp/conjet-env-home/profiles/work")
        XCTAssertEqual(paths.socket.path, "/tmp/conjet-env-home/profiles/work/run/conjetd.sock")
    }

    func testAppEnvironmentMergesExecutableFallbackPath() {
        let environment = ConjetEnvironment.app(
            processEnvironment: ["PATH": "/custom/bin:/usr/bin"],
            includeLaunchdEnvironment: false
        )

        XCTAssertEqual(
            environment["PATH"],
            "/custom/bin:/usr/bin:/opt/homebrew/bin:/usr/local/bin:/bin:/usr/sbin:/sbin"
        )
    }

    func testAppEnvironmentUsesPersistedRuntimeBindingWhenProcessEnvIsMissing() throws {
        let directory = URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true)
            .appendingPathComponent("conjet-env-tests-\(UUID().uuidString)", isDirectory: true)
        let binding = directory.appendingPathComponent("runtime-environment.json")
        defer { try? FileManager.default.removeItem(at: directory) }

        try ConjetEnvironment.persistRuntimeBinding(
            environment: [
                "CONJET_HOME": "/tmp/conjet-bound-home",
                "CONJET_PROFILE": "work",
                "PATH": "/should/not/persist"
            ],
            to: binding
        )

        let environment = ConjetEnvironment.app(
            processEnvironment: ["PATH": "/custom/bin"],
            includeLaunchdEnvironment: false,
            persistedRuntimeEnvironmentURL: binding
        )

        XCTAssertEqual(environment["CONJET_HOME"], "/tmp/conjet-bound-home")
        XCTAssertEqual(environment["CONJET_PROFILE"], "work")
        XCTAssertEqual(environment["PATH"], "/custom/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
    }

    func testSavedProfileOnlyAppliesToTheConfiguredRoot() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let binding = directory.appendingPathComponent("runtime-environment.json")
        let home = directory.appendingPathComponent("Conjet Home").path
        try ConjetEnvironment.persistRuntimeBinding(
            environment: ["CONJET_HOME": home, "CONJET_PROFILE": "amd64"],
            to: binding
        )

        func resolve(_ environment: [String: String]) -> ConjetPaths {
            ConjetPaths.default(environment: ConjetEnvironment.runtimeEnvironment(
                processEnvironment: environment,
                persistedRuntimeEnvironmentURL: binding
            ))
        }

        let named = resolve(["CONJET_HOME": home + "/"])
        XCTAssertEqual(named.home.path, home + "/profiles/amd64")
        XCTAssertEqual(named.socket.path, resolve([:]).socket.path)
        XCTAssertEqual(resolve(["CONJET_HOME": home, "CONJET_PROFILE": ""]).profileName, "amd64")
        XCTAssertEqual(resolve(["CONJET_PROFILE": "default"]).home.path, home)
        XCTAssertEqual(resolve(["CONJET_HOME": home, "CONJET_PROFILE": "work"]).home.path, home + "/profiles/work")
        let other = resolve(["CONJET_HOME": home + "-other"])
        XCTAssertEqual(other.profileName, "default")
        XCTAssertEqual(other.home.path, home + "-other")
    }

    func testProcessEnvironmentWinsOverPersistedRuntimeBinding() throws {
        let directory = URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true)
            .appendingPathComponent("conjet-env-tests-\(UUID().uuidString)", isDirectory: true)
        let binding = directory.appendingPathComponent("runtime-environment.json")
        defer { try? FileManager.default.removeItem(at: directory) }

        try ConjetEnvironment.persistRuntimeBinding(
            environment: [
                "CONJET_HOME": "/tmp/conjet-bound-home",
                "CONJET_PROFILE": "work"
            ],
            to: binding
        )

        let environment = ConjetEnvironment.app(
            processEnvironment: [
                "CONJET_HOME": "/tmp/process-home",
                "CONJET_PROFILE": "default",
                "PATH": "/custom/bin"
            ],
            includeLaunchdEnvironment: false,
            persistedRuntimeEnvironmentURL: binding
        )

        XCTAssertEqual(environment["CONJET_HOME"], "/tmp/process-home")
        XCTAssertEqual(environment["CONJET_PROFILE"], "default")
    }

    func testForwardedAppEnvironmentArgumentsOnlyIncludeSupportedKeys() {
        let arguments = ConjetEnvironment.forwardedEnvironmentArguments([
            "CONJET_HOME": "/tmp/conjet-home",
            "CONJET_PROFILE": "work",
            "UNRELATED": "ignored"
        ])

        XCTAssertEqual(arguments, [
            "--env", "CONJET_HOME=/tmp/conjet-home",
            "--env", "CONJET_PROFILE=work"
        ])
    }

    func testMenuBarRuntimeBindingPersistenceFollowsDisableFlag() {
        XCTAssertTrue(ConjetEnvironment.shouldPersistMenuBarRuntimeBinding(environment: [:]))
        XCTAssertTrue(ConjetEnvironment.shouldPersistMenuBarRuntimeBinding(environment: [
            "CONJET_DISABLE_MENU_BAR_APP": "0"
        ]))
        XCTAssertFalse(ConjetEnvironment.shouldPersistMenuBarRuntimeBinding(environment: [
            "CONJET_DISABLE_MENU_BAR_APP": "1"
        ]))
    }
}
