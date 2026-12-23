import ConjetCore
import Darwin
import Foundation

/// A separate, whole-machine x86_64 profile. Lima owns cloud-init, the
/// guest agent and local forwarding. The daemon owns the foreground run.
package final class ManagedQEMUDocker {
    static let imageName = ConjetPaths.qemuImageName
    static let imageSHA256 = "4cd967d2c58aa6971621343d372255b14ffbfe28a185cda0e3c34ac8a1eb15e6"
    static let imageURL = "https://github.com/abiosoft/colima-core/releases/download/v0.10.4/\(imageName)"
    static let startTimeout: TimeInterval = 1800

    private let paths: ConjetPaths
    private let config: ConjetConfig
    private let lima: String
    let usesDarwinReclaim: Bool
    private let environment: [String: String]
    private var run: ConjetCoreRustVMMRun?

    var isRunning: Bool { run?.isRunning == true }
    var diagnostic: String? { run?.resultSnapshot()?.message }

    /// Lima's foreground host agent is the parent of the emulator. Check
    /// that relationship in the same kernel snapshot as the RSS measurement.
    /// A stale PID file must never attribute an unrelated task to this VM.
    static func residentMiB(pidFile: URL, hostAgent: pid_t) -> Int? {
        let fd = Darwin.open(pidFile.path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)
        guard fd >= 0 else { return nil }
        defer { Darwin.close(fd) }
        var attrs = stat()
        guard fstat(fd, &attrs) == 0, attrs.st_mode & S_IFMT == S_IFREG, attrs.st_uid == geteuid(),
              (1...16).contains(attrs.st_size) else { return nil }
        var bytes = [UInt8](repeating: 0, count: Int(attrs.st_size))
        let count = bytes.withUnsafeMutableBytes { Darwin.read(fd, $0.baseAddress, $0.count) }
        guard count == bytes.count,
              let pid = pid_t(String(decoding: bytes, as: UTF8.self).trimmingCharacters(in: .newlines)),
              pid > 0, hostAgent > 0 else { return nil }
        var info = proc_taskallinfo()
        let size = Int32(MemoryLayout.size(ofValue: info))
        guard proc_pidinfo(pid, PROC_PIDTASKALLINFO, 0, &info, size) == size,
              info.pbsd.pbi_uid == geteuid(), info.pbsd.pbi_ppid == UInt32(hostAgent) else { return nil }
        return Int(info.ptinfo.pti_resident_size >> 20)
    }

    var memoryStatus: ConjetMemoryRuntimeStatus? {
        guard let run, run.isRunning else { return nil }
        let pidFile = paths.qemuInstance.appendingPathComponent("qemu.pid")
        let resident = Self.residentMiB(pidFile: pidFile, hostAgent: run.processIdentifier)
        // Free-page reporting changes the host backing, not the guest's
        // advertised RAM. There is no balloon inflation target or page ledger.
        let ceiling = config.effectiveMemoryMiB
        return ConjetMemoryRuntimeStatus(
            dynamicEnabled: usesDarwinReclaim, mode: config.memoryProfile, maxMiB: ceiling,
            minMiB: ceiling, currentTargetMiB: ceiling, balloonedMiB: 0,
            hostResidentMiB: resident, lastMetricsAt: resident == nil ? nil : Date(),
            message: usesDarwinReclaim
                ? "Automatic virtio free-page reporting with Darwin reclamation"
                : "Stock QEMU free-page reporting. macOS may retain released pages."
        )
    }

    init(paths: ConjetPaths, config: ConjetConfig, environment: [String: String] = ProcessInfo.processInfo.environment) throws {
        let searchPath = ConjetEnvironment.mergedExecutableSearchPath(environment["PATH"])
            .split(separator: ":").filter { $0.hasPrefix("/") }.joined(separator: ":")
        func tool(_ name: String) throws -> String {
            for directory in searchPath.split(separator: ":") {
                let executable = String(directory) + "/" + name
                if FileManager.default.isExecutableFile(atPath: executable) { return executable }
            }
            throw ConjetError.unavailable("Missing \(name) for x86_64. Install QEMU, Lima and the Linux x86_64 Lima guest agent.")
        }
        self.paths = paths
        self.config = config
        self.lima = try tool("limactl")
        _ = try tool("qemu-img")
        // The optional tap formula coexists with stock QEMU and reclaims
        // reported guest pages on Darwin. Only pass known names to Lima's
        // shellwords parser, even when a PATH component contains whitespace.
        let optimized = "conjet-qemu-system-x86_64"
        let stock = "qemu-system-x86_64"
        usesDarwinReclaim = (try? tool(optimized)) != nil
        if !usesDarwinReclaim { _ = try tool(stock) }
        let emulator = usesDarwinReclaim ? optimized : stock
        // With just one vCPU, TCG does not need inter-vCPU memory barriers.
        let threading = config.effectiveVMCPUs == 1 ? "single" : "multi"
        let directory = paths.qemuDirectory
        // Never inherit an existing Lima instance, QEMU overrides or SSH agent.
        self.environment = [
            "PATH": searchPath, "HOME": directory.path, "USER": NSUserName(),
            "TMPDIR": NSTemporaryDirectory(), "LANG": "en_US.UTF-8",
            "LIMA_HOME": directory.path,
            "LIMA_CACHE_HOME": directory.appendingPathComponent("_cache").path,
            "QEMU_SYSTEM_X86_64": "\(emulator) -accel tcg,thread=\(threading),tb-size=128 " +
                "-device virtio-balloon-pci,free-page-reporting=on,deflate-on-oom=on"
        ]
    }

    /// Use only the profile's Lima identity and SSH configuration, scoped to
    /// this invocation. Pass remote command arguments directly to limactl.
    package static func shellArguments(paths: ConjetPaths, config: ConjetConfig, command: [String]) throws -> [String] {
        guard config.vmBackend == .qemu, config.ssh.enabled else {
            throw ConjetError.unavailable("QEMU shell access is disabled for this profile")
        }
        guard FileManager.default.fileExists(atPath: paths.qemuInstance.appendingPathComponent("ha.pid").path) else {
            throw ConjetError.unavailable("Start the QEMU profile before connecting to it")
        }
        let instance = try Self(paths: paths, config: config)
        var env = instance.environment
        if let term = ProcessInfo.processInfo.environment["TERM"] { env["TERM"] = term }
        return ["-i"] + env.map { "\($0.key)=\($0.value)" }
            + [instance.lima, "shell", paths.qemuInstance.lastPathComponent] + command
    }

    // Lima opens this file for writes and may grow it on restart. Inspect
    // the directory entry itself before handing the instance back to Lima.
    static func hasDisk(paths: ConjetPaths) throws -> Bool {
        var info = stat()
        if lstat(paths.qemuDisk.path, &info) != 0 {
            guard errno == ENOENT else { throw ConjetError.filesystem("Cannot inspect the QEMU disk") }
            return false
        }
        guard info.st_mode & S_IFMT == S_IFREG, info.st_uid == geteuid(),
              info.st_nlink == 1, info.st_mode & 0o022 == 0 else {
            throw ConjetError.filesystem("The QEMU disk must be a regular file owned by the current user, without extra links or group or world write access")
        }
        return true
    }

    // A pre-staged copy is useful on offline hosts. The same pinned digest
    // applies to both it and the HTTPS download verified by Lima.
    static func imageLocation(paths: ConjetPaths) throws -> String {
        let local = paths.vmDirectory.appendingPathComponent(imageName)
        var info = stat()
        if lstat(local.path, &info) != 0 {
            guard errno == ENOENT else { throw ConjetError.filesystem("Cannot inspect the x86_64 guest image") }
            return imageURL
        }
        guard info.st_mode & S_IFMT == S_IFREG, info.st_uid == geteuid(),
              info.st_mode & 0o022 == 0, info.st_size == 358_298_593,
              try ConjetRootFSClosureCache.sha256Hex(fileURL: local) == imageSHA256 else {
            throw ConjetError.decoding("The staged x86_64 guest image does not match the pinned release")
        }
        return local.path
    }

    static func configuration(paths: ConjetPaths, config: ConjetConfig, image: String) throws -> Data {
        let folders = try ConjetSharedDirectory.validated(config.sharedDirectories)
        let mounts: [[String: Any]] = try folders.flatMap { folder -> [[String: Any]] in
            // Lima expands Go template expressions inside path fields.
            guard !folder.path.contains("{{"), !folder.path.contains(","),
                  config.enableRemovableHostMounts || !folder.path.hasPrefix("/Volumes/") else {
                throw ConjetError.invalidArgument("Cannot mount this folder in the QEMU profile: \(folder.path)")
            }
            // Foundation canonicalizes /private/tmp to /tmp, whereas Compose
            // may send getcwd(3)'s physical path. Linux has no such alias.
            let physical = try ManagedNativeDocker.canonicalDirectory(URL(fileURLWithPath: folder.path)).path
            var destinations = [folder.path]
            if physical != folder.path { destinations.append(physical) }
            return destinations.map {
                ["location": physical, "mountPoint": $0, "writable": !folder.readOnly]
            }
        }
        guard !paths.dockerSocket.path.contains("{{") else {
            throw ConjetError.invalidArgument("Invalid QEMU socket path")
        }
        let spec: [String: Any] = [
            "minimumLimaVersion": "2.3.0", "vmType": "qemu", "arch": "x86_64",
            "cpus": config.effectiveVMCPUs, "memory": "\(config.effectiveMemoryMiB)MiB",
            "disk": "\(config.diskGiB)GiB",
            "images": [["location": image, "arch": "x86_64", "digest": "sha256:\(imageSHA256)"]],
            "mountType": "9p", "mounts": mounts,
            "ssh": ["loadDotSSHPubKeys": false, "forwardAgent": false, "forwardX11": false],
            "containerd": ["system": false, "user": false],
            "upgradePackages": false, "propagateProxyEnv": false,
            "hostResolver": ["hosts": ["host.docker.internal": "host.lima.internal"]],
            "provision": [
                ["mode": "dependency", "skipDefaultDependencyResolution": true, "script": dns],
                ["mode": "system", "script": docker]
            ] as [[String: Any]],
            "portForwards": [["guestSocket": "/run/conjet-docker.sock", "hostSocket": paths.dockerSocket.path]]
        ]
        return try JSONSerialization.data(withJSONObject: spec, options: [.sortedKeys, .withoutEscapingSlashes])
    }

    // The pinned minimal image uses networkd without systemd-resolved.
    // Use the resolver supplied by the virtual network on each boot.
    private static let dns = #"""
    #!/bin/sh
    set -eu
    dns=$(sed -n 's/^DNS=//p' /run/systemd/netif/leases/*)
    test -n "$dns"
    for server in $dns; do
        printf 'nameserver %s\n' "$server"
    done >/run/conjet-resolv.conf
    ln -sfn /run/conjet-resolv.conf /etc/resolv.conf
    """#

    // Expose a boot-scoped endpoint only after networking and Docker are ready.
    private static let docker = """
    #!/bin/sh
    set -eu
    systemctl start docker
    usermod -aG docker {{.User}}
    ln -sfn /var/run/docker.sock /run/conjet-docker.sock
    """

    func start() throws {
        let directory = paths.qemuDirectory
        let instance = paths.qemuInstance
        guard instance.appendingPathComponent("ssh.sock.XXXXXXXXXXXXXXXX").path.utf8CString.count <= 104,
              !directory.path.contains(","), !directory.path.contains("{{") else {
            throw ConjetError.invalidArgument("QEMU needs a shorter profile path without commas or template expressions")
        }
        try makePrivateDirectory(directory)
        var attrs = stat()
        guard lstat(paths.dockerSocket.path, &attrs) != 0, errno == ENOENT else {
            throw ConjetError.unavailable("A Docker endpoint already exists in this profile")
        }
        let existing = FileManager.default.fileExists(atPath: instance.path)
        if existing {
            try makePrivateDirectory(instance)
            for file in ["ha.pid", "qemu.pid"] where FileManager.default.fileExists(atPath: instance.appendingPathComponent(file).path) {
                throw ConjetError.unavailable("QEMU has an unconfirmed previous session in this profile")
            }
        }
        let diskExists = try Self.hasDisk(paths: paths)
        let image = try diskExists ? Self.imageURL : Self.imageLocation(paths: paths)
        let data = try Self.configuration(paths: paths, config: config, image: image)
        let specification = existing ? instance.appendingPathComponent("lima.yaml") : directory.appendingPathComponent(instance.lastPathComponent + ".yaml")
        try data.write(to: specification, options: .atomic)
        var arguments = ["start", "--foreground", "--tty=false"]
        arguments += existing ? [instance.lastPathComponent] : ["--name=\(instance.lastPathComponent)", specification.path]
        let process = try ConjetCoreRustVMMRun(
            executable: lima, arguments: arguments,
            stdoutPath: paths.logsDirectory.appendingPathComponent("qemu.stdout.log").path,
            stderrPath: paths.logsDirectory.appendingPathComponent("qemu.stderr.log").path,
            environment: environment, name: "QEMU via Lima"
        )
        try process.start()
        run = process
    }

    func stop() -> Bool {
        guard let run else { return true }
        // A foreground Lima host agent handles SIGINT via a QMP powerdown.
        let stopped = !run.isRunning || run.stop(timeoutSeconds: 18, interrupt: true)
        let instance = paths.qemuInstance
        return stopped && ["ha.pid", "qemu.pid"].allSatisfy {
            !FileManager.default.fileExists(atPath: instance.appendingPathComponent($0).path)
        }
    }
}
