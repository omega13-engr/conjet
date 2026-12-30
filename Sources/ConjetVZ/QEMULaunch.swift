import ConjetCore
import Darwin
import Foundation

/// Keep the executable names passed to Lima's shellwords parser independent
/// of user-provided paths.
struct QEMULaunch {
    private static let darwin = "conjet-qemu-system-x86_64"
    private static let stock = "qemu-system-x86_64"
    private static let hybrid = "qemu-system-x86_64.hybrid"
    private static let hybridPackage = "Conjet-Hybrid-4"
    private static let hybridOptions = "tcg,thread=multi,tb-size=128,hybrid=on"

    let emulator: String
    let fallbackReason: String?
    var usesHybrid: Bool { emulator == Self.hybrid }

    func usesDarwinReclaim(effective: ConjetQEMUAccelerator?) -> Bool {
        emulator == Self.darwin || (usesHybrid && effective == .hybrid)
    }

    func command(cpus: Int) -> String {
        // Keep translations hot across repeated Docker starts on managed MTTCG.
        let cacheMiB = emulator == Self.darwin && cpus > 1 ? 192 : 128
        // The handoff engine requires MTTCG even with one vCPU. Nehalem
        // avoids exposing unsupported features such as AVX to the guest.
        let options =
            usesHybrid
            ? "\(Self.hybridOptions) -cpu Nehalem"
            : "tcg,thread=\(cpus == 1 ? "single" : "multi"),tb-size=\(cacheMiB)"
        return "\(emulator) -accel \(options) -device virtio-balloon-pci,free-page-reporting=on,deflate-on-oom=on"
    }

    static func resolve(
        config: ConjetConfig, searchPath: String,
        hostSupported: () -> Bool = hybridHostSupported,
        probe: (String, String) -> Bool = acceptsHybrid,
        executable: (String) -> Bool = FileManager.default.isExecutableFile(atPath:)
    ) throws -> Self {
        func available(_ name: String) -> Bool {
            searchPath.split(separator: ":").contains { executable("\($0)/\(name)") }
        }
        if config.qemuAccelerator == .stock {
            guard available(stock) else {
                throw ConjetError.unavailable("Missing \(stock) for --qemu-accel stock. Install QEMU.")
            }
            return Self(emulator: stock, fallbackReason: nil)
        }
        func tcg(_ reason: String? = nil) throws -> Self {
            guard available(darwin) else {
                // Preserve the compatibility fallback of an explicitly
                // selected Hybrid profile on machines with only stock QEMU.
                if let reason, available(stock) {
                    return Self(emulator: stock, fallbackReason: reason)
                }
                let prefix = reason.map { "Hybrid unavailable (\($0)). " } ?? ""
                throw ConjetError.unavailable(
                    "\(prefix)Missing \(darwin). Run 'brew install omega13-engr/conjet/conjet-qemu' "
                    + "or explicitly select --qemu-accel stock without Darwin reclamation.")
            }
            return Self(emulator: darwin, fallbackReason: reason)
        }
        guard config.qemuAccelerator == .hybrid else { return try tcg() }
        guard (1...8).contains(config.effectiveVMCPUs) else {
            return try tcg("Hybrid supports at most 8 vCPUs")
        }
        // On q35 the 2 GiB PCI hole counts toward the engine's 32 GiB GPA limit.
        guard config.effectiveMemoryMiB <= 30 * 1024 else {
            return try tcg("Hybrid supports at most 30 GiB on q35")
        }
        guard hostSupported() else {
            return try tcg("Hybrid requires Apple silicon, macOS 15 or later and Hypervisor.framework")
        }
        guard available(hybrid) else {
            return try tcg("missing \(hybrid)")
        }
        guard probe(hybrid, searchPath) else {
            return try tcg("the Hybrid QEMU startup probe failed or the build lacks \(hybridPackage)")
        }
        return Self(emulator: hybrid, fallbackReason: nil)
    }

    private static func hybridHostSupported() -> Bool {
        #if arch(arm64)
            if #available(macOS 15, *) {
                var supported: Int32 = 0
                var size = MemoryLayout.size(ofValue: supported)
                return sysctlbyname("kern.hv_support", &supported, &size, nil, 0) == 0 && supported == 1
            }
        #endif
        return false
    }

    /// The accelerator flag alone does not establish support for page
    /// reporting, the shutdown handoff or a shared guest timestamp clock.
    private static func acceptsHybrid(emulator: String, searchPath: String) -> Bool {
        let commands = """
            {"execute":"qmp_capabilities","id":"caps"}
            {"execute":"quit","id":"quit"}

            """
        guard
            let result = try? ProcessRunner.runWithInput(
                "/usr/bin/env",
                [
                    "-i", "PATH=\(searchPath)", emulator, "-accel", hybridOptions,
                    "-machine", "none", "-nodefaults", "-display", "none", "-S", "-qmp", "stdio",
                ],
                standardInput: Data(commands.utf8), timeoutSeconds: 5
            ), result.succeeded
        else { return false }
        return supportsHybrid(result.stdout)
    }

    static func supportsHybrid(_ output: String) -> Bool {
        var ready = false
        var replies = Set<String>()
        for line in output.split(whereSeparator: \.isNewline) {
            guard let record = try? JSONSerialization.jsonObject(with: Data(line.utf8)) as? [String: Any],
                record["error"] == nil
            else { return false }
            if let greeting = record["QMP"] as? [String: Any] {
                guard let version = greeting["version"] as? [String: Any],
                    version["package"] as? String == hybridPackage
                else { return false }
                ready = true
            } else if ready, record["return"] is [String: Any], let id = record["id"] as? String {
                replies.insert(id)
            }
        }
        return replies == ["caps", "quit"]
    }
}

/// Lima 2.3 records the emulator's stderr as JSON lines. Only consume
/// diagnostics attributed to QEMU, never guest serial or provisioner text.
struct QEMUHybridBoot {
    private var offset: off_t = 0
    private var pendingCPUs: Set<Int>
    private(set) var observedReclaim = false
    private(set) var status = ConjetQEMUAccelerationStatus(
        requested: .hybrid, effective: nil, message: "Hybrid requested, engine handoff unconfirmed"
    )

    init(cpus: Int) {
        pendingCPUs = Set(0..<cpus)
    }

    mutating func observe(log: URL) throws {
        let descriptor = Darwin.open(log.path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)
        guard descriptor >= 0 else { return }
        defer { Darwin.close(descriptor) }
        var info = stat()
        guard fstat(descriptor, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
            info.st_uid == geteuid(), info.st_size > offset
        else { return }
        // Bound work per readiness poll and leave a partial record for the next poll.
        var bytes = [UInt8](repeating: 0, count: Int(min(info.st_size - offset, 64 * 1024)))
        let count = bytes.withUnsafeMutableBytes { pread(descriptor, $0.baseAddress, $0.count, offset) }
        guard count > 0 else { return }
        guard let end = bytes.prefix(count).lastIndex(of: 10) else {
            if count == 64 * 1024 { offset += off_t(count) }
            return
        }
        offset += off_t(end + 1)
        for line in bytes[..<end].split(separator: 10) {
            guard let record = try? JSONSerialization.jsonObject(with: Data(line)) as? [String: Any],
                let message = record["msg"] as? String, message.hasPrefix("qemu[stderr]: "),
                message.contains("hvdbt:")
            else { continue }
            if message.contains("hvdbt: monitor fault") || message.contains("would not join the engine")
                || message.contains("hvdbt: failed to restore reported RAM")
                || message.contains("hvdbt: failed to remap reported RAM")
            {
                throw ConjetError.unavailable(
                    "Hybrid Hypervisor failed during boot. Stop the profile and start with --qemu-accel tcg.")
            }
            if message.contains("staying on TCG") {
                status = .init(
                    requested: .hybrid, effective: .tcg, message: "Hybrid startup declined, running on QEMU TCG")
            } else if message.contains("hvdbt: reclaimed reported RAM") {
                observedReclaim = true
            } else if message.contains("hvdbt: the engine takes over") {
                pendingCPUs.remove(0)
            } else if let range = message.range(of: "hvdbt: vCPU ") {
                let fields = message[range.upperBound...].split(separator: " ", maxSplits: 2)
                if fields.count >= 2, fields[1] == "joins", let cpu = Int(fields[0]), cpu > 0 {
                    pendingCPUs.remove(cpu)
                }
            }
            if pendingCPUs.isEmpty, status.effective == nil {
                status = .init(requested: .hybrid, effective: .hybrid, message: "Hybrid handoff confirmed on all vCPUs")
            }
        }
    }
}
