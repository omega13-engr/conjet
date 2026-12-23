import Foundation

#if arch(arm64)
import Hypervisor
#endif

/// Limits for a profile on this Mac. A sparse disk consumes space as it is
/// written, so its logical ceiling is the backing volume's total capacity.
public struct ConjetHostCapacity: Equatable, Sendable {
    public let cpuCount: Int
    public let memoryMiB: Int
    public let diskGiB: Int
    public let minimumDiskGiB: Int

    public static func current(paths: ConjetPaths, nativeDocker: Bool, backend: ConjetVMBackend = .hvfExperimental) throws -> Self {
        let process = ProcessInfo.processInfo
        var cpus = process.processorCount
        var memoryBytes = process.physicalMemory
        #if arch(arm64)
        var hypervisorLimit: UInt32 = 0
        if backend == .hvfExperimental, hv_vm_get_max_vcpu_count(&hypervisorLimit) == 0, hypervisorLimit > 0 {
            cpus = min(cpus, Int(hypervisorLimit))
        }
        // Jetstream maps guest RAM above the 1 GiB MMIO region (aarch64::RAM_BASE).
        var ipaBits: UInt32 = 0
        if backend == .hvfExperimental, hv_vm_config_get_max_ipa_size(&ipaBits) == 0, (31..<64).contains(ipaBits) {
            memoryBytes = min(memoryBytes, (UInt64(1) << ipaBits) - (1 << 30))
        }
        #endif

        let manager = FileManager.default
        let nativeDirectory = paths.runDirectory.appendingPathComponent("native-data", isDirectory: true)
        var directory = nativeDocker && backend != .qemu ? nativeDirectory : paths.vmDirectory
        // A new profile may not have created its data directories yet.
        while !manager.fileExists(atPath: directory.path), directory.path != "/" {
            directory.deleteLastPathComponent()
        }
        let attributes = try manager.attributesOfFileSystem(forPath: directory.path)
        guard let bytes = (attributes[.systemSize] as? NSNumber)?.uint64Value, bytes > 0 else {
            throw ConjetError.unavailable("Cannot determine the profile volume capacity at \(directory.path)")
        }

        return Self(
            cpuCount: cpus,
            memoryMiB: Int(memoryBytes >> 20),
            diskGiB: Int(bytes >> 30),
            // The pinned x86_64 cloud disk is 3.5 GiB before expansion.
            minimumDiskGiB: backend == .qemu ? qemuDiskMinimum(paths: paths) : (nativeDocker ? nativeDiskMinimum(paths: paths) : 1)
        )
    }

    // Read metadata only. Never follow a replacement symlink to choose a disk size.
    public static func nativeDiskMinimum(paths: ConjetPaths) -> Int {
        minimumDiskSize(paths.runDirectory.appendingPathComponent("native-data/volume.raw"), base: ConjetConfig.nativeDiskTemplateGiB)
    }

    static func qemuDiskMinimum(paths: ConjetPaths, fallback: Int = 4) -> Int {
        minimumDiskSize(paths.qemuDisk, base: 4, fallback: fallback)
    }

    private static func minimumDiskSize(_ image: URL, base: Int, fallback: Int? = nil) -> Int {
        guard let attributes = try? FileManager.default.attributesOfItem(atPath: image.path),
            attributes[.type] as? FileAttributeType == .typeRegular,
            let bytes = (attributes[.size] as? NSNumber)?.uint64Value,
            bytes.isMultiple(of: 1 << 30)
        else { return fallback ?? base }
        return max(base, Int(bytes >> 30))
    }

    func validate(_ config: ConjetConfig) throws {
        guard config.vmCPUs > 0 else {
            throw ConjetError.invalidArgument("--cpu must be at least 1")
        }
        guard config.vmCPUs <= cpuCount else {
            throw ConjetError.invalidArgument("--cpu \(config.vmCPUs) exceeds this Mac's maximum of \(cpuCount) vCPUs")
        }
        guard config.memoryMiB >= ConjetProfileMemoryBounds.minimumMiB else {
            throw ConjetError.invalidArgument("--memory must be at least \(ConjetProfileMemoryBounds.minimumMiB) MiB")
        }
        guard config.memoryMiB <= memoryMiB else {
            throw ConjetError.invalidArgument(
                "--memory \(Self.memorySize(config.memoryMiB)) exceeds this Mac's VM memory limit of \(Self.memorySize(memoryMiB))"
            )
        }
        guard config.diskGiB >= minimumDiskGiB else {
            if minimumDiskGiB > (config.vmBackend == .qemu ? 4 : ConjetConfig.nativeDiskTemplateGiB) {
                throw ConjetError.invalidArgument(
                    "--disk \(config.diskGiB) GiB would shrink the existing \(minimumDiskGiB) GiB \(config.vmBackend == .qemu ? "QEMU" : "native") disk"
                )
            }
            throw ConjetError.invalidArgument(
                "--disk \(config.diskGiB) GiB is below the minimum of \(minimumDiskGiB) GiB for this profile"
            )
        }
        guard config.diskGiB <= diskGiB else {
            throw ConjetError.invalidArgument(
                "--disk \(config.diskGiB) GiB exceeds the profile volume capacity of \(diskGiB) GiB")
        }
        if config.vmBackend == .qemu {
            guard config.architecture == "x86_64", config.containerRuntime != .ociDirect else {
                throw ConjetError.invalidArgument("The QEMU backend requires x86_64 and Docker")
            }
            guard config.diskImagePath == nil, config.kernelImagePath == nil else {
                throw ConjetError.invalidArgument("QEMU uses its own verified x86_64 image and profile disk")
            }
            guard config.networkEgressMode == .host, config.networkBindPolicy == .secureLocal else {
                throw ConjetError.invalidArgument("QEMU requires host networking and the secure-local bind policy")
            }
        } else if config.containerRuntime == .nativeDocker {
            guard ["aarch64", "arm64"].contains(config.architecture) else {
                throw ConjetError.invalidArgument("Native Docker requires ARM64 (--arch aarch64)")
            }
            guard config.diskImagePath == nil, config.kernelImagePath == nil else {
                throw ConjetError.invalidArgument("Native Docker requires the packaged disk and kernel images")
            }
        }
    }

    public static func memorySize(_ mib: Int) -> String {
        mib.isMultiple(of: 1024) ? "\(mib / 1024) GiB" : "\(mib) MiB"
    }
}

extension ConjetConfig {
    /// Switching engines must not resize one disk to the other engine's ceiling.
    public mutating func selectExistingDisk(paths: ConjetPaths) {
        if vmBackend == .qemu {
            diskGiB = ConjetHostCapacity.qemuDiskMinimum(paths: paths, fallback: Self.nativeDiskTemplateGiB)
        } else if containerRuntime == .nativeDocker {
            diskGiB = ConjetHostCapacity.nativeDiskMinimum(paths: paths)
        }
    }

    public func validateHostCapacity(paths: ConjetPaths) throws {
        try ConjetHostCapacity.current(paths: paths, nativeDocker: containerRuntime == .nativeDocker, backend: vmBackend).validate(self)
    }
}
