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
    private var lima: String?
    private(set) var directBoot = false
    private let launch: QEMULaunch
    private var hybridBoot: QEMUHybridBoot
    private let environment: [String: String]
    private var run: ConjetCoreRustVMMRun?
    private var exitReclaim = HybridExitReclaim()
    private var buildReclaim: QEMUBuildReclaim?
    private var projectBinds: QEMUProjectBinds?

    var isRunning: Bool { run?.isRunning == true && projectBinds?.isRunning != false }
    var diagnostic: String? { run?.resultSnapshot()?.message }
    var usesDarwinReclaim: Bool { launch.usesDarwinReclaim(effective: acceleration.effective) }
    private var memoryMessage: String {
        guard usesDarwinReclaim else {
            return launch.usesHybrid
                ? "Virtio free-page reporting. Darwin reclamation is unconfirmed."
                : "Stock QEMU free-page reporting. macOS may retain released pages."
        }
        let reporting: String
        if launch.usesHybrid {
            reporting = hybridBoot.observedReclaim
                ? "Hybrid returned guest-reported free pages to macOS during boot"
                : "Hybrid reclamation enabled. No completed free-page report observed during boot"
        } else {
            reporting = "Automatic virtio free-page reporting with Darwin reclamation"
        }
        guard directBoot else { return reporting }
        return reporting + (buildReclaim?.isRunning == true
            ? ". BuildKit exit monitor running." : ". BuildKit exit monitor unavailable.")
    }
    var acceleration: ConjetQEMUAccelerationStatus {
        if launch.usesHybrid { return hybridBoot.status }
        let custom = launch.usesDarwinReclaim(effective: .tcg)
        let name = custom ? "Conjet QEMU TCG" : "Stock QEMU TCG"
        let message = launch.fallbackReason.map { "Using \(name) instead of Hybrid (\($0))" } ?? name
        return .init(requested: config.qemuAccelerator, effective: custom ? .tcg : .stock, message: message)
    }

    func checkHybridBoot() throws {
        guard launch.usesHybrid, let run else { return }
        let instance = paths.qemuInstance
        // Lima replaces ha.stderr.log on launch. Ignore a previous boot's
        // markers until this foreground agent owns a live emulator.
        let pidFile = instance.appendingPathComponent("qemu.pid")
        guard Self.residentMiB(pidFile: pidFile, hostAgent: run.processIdentifier) != nil else { return }
        try hybridBoot.observe(log: instance.appendingPathComponent("ha.stderr.log"))
    }

    func recordReadyMemory(report: @escaping @Sendable (Bool) -> Void) {
        guard usesDarwinReclaim else { return }
        if launch.usesHybrid { exitReclaim.readyMiB = memoryStatus?.hostResidentMiB }
        guard directBoot, let run, let lima, let tools = AMD64Appliance.bundledDirectory?.deletingLastPathComponent()
        else { return }
        let helper = tools.appendingPathComponent("ConjetCoreVMM/conjet-buildkit-bridge")
        guard FileManager.default.isExecutableFile(atPath: helper.path) else { return }
        let pidFile = paths.qemuInstance.appendingPathComponent("qemu.pid")
        let agent = run.processIdentifier
        let reserve = config.memoryPolicy.dynamicMemoryCacheAllowanceMiB
        let arguments =
            ["-i"] + environment.map { "\($0.key)=\($0.value)" }
            + [
                lima, "shell", "--tty=false", "--workdir", "/", paths.qemuInstance.lastPathComponent,
                "--", "sudo", "-n", "/bin/sh", "-ec",
            ]
        // Core already tunes Hybrid at boot. Apply only the page settings to
        // TCG after Docker readiness, preserving the disk and Docker init policy.
        let memory = config.effectiveMemoryMiB
        let configureTCG = !launch.usesHybrid
        buildReclaim = try? QEMUBuildReclaim(
            helper: helper, socket: QEMUProjectBinds.backend(paths, config),
            prepare: {
                guard configureTCG else { return }
                let script = ManagedQEMUDocker.pageReportingScript(memoryMiB: memory)
                _ = try? ProcessRunner.run("/usr/bin/env", arguments + [script], timeoutSeconds: 4)
            },
            footprint: {
                Self.residentMiB(pidFile: pidFile, hostAgent: agent, includeCompressed: true)
            },
            reclaim: { growth in
                let script = QEMUBuildReclaim.script(growthMiB: growth, reserveMiB: reserve)
                let result = try? ProcessRunner.run("/usr/bin/env", arguments + [script], timeoutSeconds: 4)
                report(result?.succeeded == true)
            })
    }

    // Only a confirmed Hybrid run owns this maintenance operation. The
    // management connection never accepts container names or event payloads.
    func containerExited(report: @escaping @Sendable (Bool) -> Void) {
        guard acceleration.effective == .hybrid, hybridBoot.observedReclaim, let run, run.isRunning, let lima else { return }
        let pidFile = paths.qemuInstance.appendingPathComponent("qemu.pid")
        let currentRSS: @Sendable () -> Int? = { [agent = run.processIdentifier] in
            Self.residentMiB(pidFile: pidFile, hostAgent: agent)
        }
        guard let resident = currentRSS() else { return }
        let arguments = ["-i"] + environment.map { "\($0.key)=\($0.value)" }
            + [lima, "shell", paths.qemuInstance.lastPathComponent, "--",
               "sudo", "-n", "/bin/sh", "-ec", HybridExitReclaim.script]
        exitReclaim.schedule(residentMiB: resident, currentResidentMiB: currentRSS) {
            do {
                let result = try ProcessRunner.run("/usr/bin/env", arguments, timeoutSeconds: 2)
                guard result.succeeded else {
                    report(false)
                    return false
                }
                guard result.stdout.trimmingCharacters(in: .whitespacesAndNewlines) == "compacted" else { return false }
                report(true)
                return true
            } catch {
                report(false)
                return false
            }
        }
    }

    /// Lima's foreground host agent is the parent of the emulator. Check
    /// that relationship in the same kernel snapshot as the RSS measurement.
    /// A stale PID file must never attribute an unrelated task to this VM.
    static func residentMiB(pidFile: URL, hostAgent: pid_t, includeCompressed: Bool = false) -> Int? {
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
        let resident = Int(info.ptinfo.pti_resident_size >> 20)
        guard includeCompressed else { return resident }
        // Activity Monitor also charges compressed VM pages. Use the
        // footprint only for budgeting. Keep hostResidentMiB literal RSS.
        var usage = rusage_info_v2()
        let result = withUnsafeMutablePointer(to: &usage) { pointer in
            pointer.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) {
                proc_pid_rusage(pid, RUSAGE_INFO_V2, $0)
            }
        }
        return result == 0 ? max(resident, Int(usage.ri_phys_footprint >> 20)) : resident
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
            message: memoryMessage
        )
    }

    private static func tool(_ name: String, searchPath: String) throws -> String {
        for directory in searchPath.split(separator: ":") {
            let executable = String(directory) + "/" + name
            if FileManager.default.isExecutableFile(atPath: executable) { return executable }
        }
        throw ConjetError.unavailable(
            "Missing \(name) for x86_64. Install QEMU, Lima and the Linux x86_64 Lima guest agent.")
    }

    private static func searchPath(_ environment: [String: String]) -> String {
        // GUI launches can lack the user's shell PATH. Include unlinked
        // Homebrew kegs and per-user installs without running brew on boot.
        let local = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".local/bin").path
        return (ConjetEnvironment.mergedExecutableSearchPath(environment["PATH"])
            + ":/opt/homebrew/opt/conjet-qemu/bin:/usr/local/opt/conjet-qemu/bin:\(local)")
            .split(separator: ":").filter { $0.hasPrefix("/") }.joined(separator: ":")
    }

    private static func limaEnvironment(paths: ConjetPaths, searchPath: String) -> [String: String] {
        let directory = paths.qemuDirectory
        // Never inherit an existing Lima instance, QEMU overrides or SSH agent.
        return [
            "PATH": searchPath, "HOME": directory.path, "USER": NSUserName(),
            "TMPDIR": NSTemporaryDirectory(),
            "LANG": "en_US.UTF-8",
            "LIMA_HOME": directory.path,
            "LIMA_CACHE_HOME": directory.appendingPathComponent("_cache").path,
        ]
    }

    init(
        paths: ConjetPaths, config: ConjetConfig, environment: [String: String] = ProcessInfo.processInfo.environment
    ) throws {
        let searchPath = Self.searchPath(environment)
        self.paths = paths
        self.config = config
        launch = try QEMULaunch.resolve(config: config, searchPath: searchPath)
        _ = try Self.tool("qemu-img", searchPath: searchPath)
        hybridBoot = QEMUHybridBoot(cpus: launch.usesHybrid ? config.effectiveVMCPUs : 1)
        var env = Self.limaEnvironment(paths: paths, searchPath: searchPath)
        env["QEMU_SYSTEM_X86_64"] = launch.command(cpus: config.effectiveVMCPUs)
            + QEMUProjectBinds.transport(paths, config)
        self.environment = env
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
        let searchPath = Self.searchPath(ProcessInfo.processInfo.environment)
        let lima = try AMD64Downloads.prepare(paths: paths, fetch: nil).controller
            ?? Self.tool("limactl", searchPath: searchPath)
        var env = Self.limaEnvironment(paths: paths, searchPath: searchPath)
        if let term = ProcessInfo.processInfo.environment["TERM"] { env["TERM"] = term }
        return ["-i"] + env.map { "\($0.key)=\($0.value)" }
            + [lima, "shell", paths.qemuInstance.lastPathComponent] + command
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

    static func configuration(
        paths: ConjetPaths, config: ConjetConfig, image: String, usesHybrid: Bool = false,
        appliance: AMD64Appliance? = nil
    ) throws -> Data {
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
        var spec: [String: Any] = [
            "minimumLimaVersion": "2.3.0", "vmType": "qemu", "arch": "x86_64",
            "cpus": config.effectiveVMCPUs, "memory": "\(config.effectiveMemoryMiB)MiB",
            "disk": "\(config.diskGiB)GiB",
            "mountType": "9p", "mounts": mounts,
            "ssh": ["loadDotSSHPubKeys": false, "forwardAgent": false, "forwardX11": false],
            "containerd": ["system": false, "user": false],
            "upgradePackages": false, "propagateProxyEnv": false,
            "hostResolver": ["hosts": ["host.docker.internal": "host.lima.internal"]],
            "portForwards": [["guestSocket": "/run/conjet-docker.sock", "hostSocket": QEMUProjectBinds.backend(paths, config).path]],
        ]
        if let appliance {
            spec["images"] = [appliance.image]
            spec["user"] = ["name": "conjet", "uid": 1000, "home": "/home/conjet", "shell": "/bin/bash"]
            spec["firmware"] = ["legacyBIOS": true]
            let data = try AMD64Appliance.bootData(
                mounts: mounts, hybrid: usesHybrid, memoryMiB: config.effectiveMemoryMiB)
            spec["provision"] = [["mode": "data", "path": "/run/conjet-boot", "content": data]]
        } else {
            spec["images"] = [["location": image, "arch": "x86_64", "digest": "sha256:\(imageSHA256)"]]
            var provision: [[String: Any]] = []
            if usesHybrid {
                provision.append(["mode": "boot", "script": hybridDockerInit])
            }
            provision.append(["mode": "dependency", "skipDefaultDependencyResolution": true, "script": dns])
            provision.append([
                "mode": "system", "script": docker(hybridMemoryMiB: usesHybrid ? config.effectiveMemoryMiB : nil),
            ])
            spec["provision"] = provision
        }
        return try JSONSerialization.data(withJSONObject: spec, options: [.sortedKeys, .withoutEscapingSlashes])
    }

    // Ubuntu restores containers before Lima's system provisioning. Apply
    // Docker's default in early cloud-init, including for existing containers
    // with no explicit Init choice. Use only the pinned vendor service and
    // a boot-scoped override so switching back to TCG needs no migration.
    private static let hybridDockerInit = #"""
        (
            [ -x /usr/libexec/docker/docker-init ] || exit 0
            unit=/usr/lib/systemd/system/docker.service
            start='/usr/bin/dockerd -H fd:// --containerd=/run/containerd/containerd.sock'
            [ "$(systemctl show -p FragmentPath --value docker.service)" = "$unit" ] || exit 0
            overrides=$(systemctl show -p DropInPaths --value docker.service) || exit 1
            [ -z "$overrides" ] && [ "$(sed -n 's/^ExecStart=//p' "$unit")" = "$start" ] || exit 0
            config=/etc/docker/daemon.json
            if [ -e "$config" ] || [ -L "$config" ]; then
                [ -f "$config" ] && [ ! -L "$config" ] || exit 0
                python3 -IB -c '
        import json, sys
        config = json.load(sys.stdin)
        sys.exit(not isinstance(config, dict) or "init" in config or "init-path" in config)
        ' < "$config" || exit 0
            fi
            dir=/run/systemd/system/docker.service.d
            mkdir -p "$dir" || exit 1
            tmp=$(mktemp "$dir/.conjet-init.XXXXXX") || exit 1
            trap 'rm -f "$tmp"' EXIT
            printf '[Service]\nExecStart=\nExecStart=%s --init\n' "$start" >"$tmp" &&
                chmod 644 "$tmp" && mv "$tmp" "$dir/90-conjet-init.conf" &&
                systemctl daemon-reload
        ) || echo 'Conjet: could not configure guest Docker signal forwarding' >&2
        """#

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

    // Free pages on Linux's per-CPU lists are invisible to virtio reporting.
    // Target ~8 MiB across the guest, subject to the kernel's zone minimums.
    // After repeated releases many blocks are smaller than the default 2 MiB
    // reporting threshold. Order 2 lets Linux report blocks down to 16 KiB.
    // Both adjustments last one boot and preserve nondefault guest values.
    // Read the number in one buffer. A byte-at-a-time shell read can hit EOF
    // after the first digit on numeric procfs entries.
    static func pageReportingScript(memoryMiB: Int) -> String {
        #"""
        pcp=/proc/sys/vm/percpu_pagelist_high_fraction
        order=/sys/module/page_reporting/parameters/page_reporting_order
        if [ -r "$pcp" ] && [ -w "$pcp" ] && grep -qx 0 "$pcp"; then
            if ! printf '%s\n' \#(max(8, memoryMiB / 8)) > "$pcp"; then
                echo 'Conjet: could not tune guest page lists' >&2
            elif [ -r "$order" ] && [ -w "$order" ] && grep -qx 9 "$order"; then
                printf '\#(HybridExitReclaim.reportingOrder)\n' > "$order" || echo 'Conjet: could not tune guest page reporting' >&2
            fi
        fi
        """#
    }

    private static func docker(hybridMemoryMiB: Int?) -> String {
        let pageLists = hybridMemoryMiB.map(pageReportingScript(memoryMiB:))
        return """
            #!/bin/sh
            set -eu
            \(pageLists ?? "")
            systemctl start docker
            usermod -aG docker {{.User}}
            ln -sfn /var/run/docker.sock /run/conjet-docker.sock
            """
    }

    func start(progress: (String) -> Void, checkCancellation: () throws -> Void) throws {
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
        let (controller, appliance) = try AMD64Downloads.prepare(
            paths: paths, fetch: AMD64Downloads.download, progress: progress, checkCancellation: checkCancellation)
        try checkCancellation()
        let lima = try controller ?? Self.tool("limactl", searchPath: Self.searchPath(environment))
        self.lima = lima
        directBoot = appliance != nil
        let image = try diskExists || appliance != nil ? Self.imageURL : Self.imageLocation(paths: paths)
        let data = try Self.configuration(
            paths: paths, config: config, image: image, usesHybrid: launch.usesHybrid, appliance: appliance)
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
        if !diskExists { try appliance?.pinNewDisk(paths: paths) }
        try process.start()
        run = process
        if config.enableHostMounts {
            projectBinds = try QEMUProjectBinds(paths: paths, config: config, environment: environment)
        }
    }

    func stop() -> Bool {
        guard let run else { return true }
        // Do not start a delayed management command during powerdown.
        // An in-flight one can drain while the guest shuts down.
        exitReclaim.cancel()
        buildReclaim?.cancel()
        // A foreground Lima host agent handles SIGINT via a QMP powerdown.
        let stopped = !run.isRunning || run.stop(timeoutSeconds: 18, interrupt: true)
        let mountsStopped = projectBinds?.finish() ?? true
        let instance = paths.qemuInstance
        let drained = buildReclaim?.finish() ?? true
        return stopped && mountsStopped && drained && exitReclaim.finish() && ["ha.pid", "qemu.pid"].allSatisfy {
            !FileManager.default.fileExists(atPath: instance.appendingPathComponent($0).path)
        }
    }
}
