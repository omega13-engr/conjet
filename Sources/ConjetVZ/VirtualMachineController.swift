import ConjetCore
import Darwin
import Foundation

public final class VirtualMachineController {
    private let queue = DispatchQueue(label: "dev.conjet.vm")
    private let operationLock = NSLock()
    private let progressLock = NSLock()
    private var state: VMRunState = .stopped
    private var phase: String?
    private var events: [VMRuntimeEvent] = []
    private let maxEventCount = 16
    private var hvfRun: ConjetCoreRustVMMRun?
    private var nativeRun: ManagedNativeDocker?
    private var qemuRun: ManagedQEMUDocker?
    private var cancelQEMUBoot = false
    private var activeNetworkEgressMode: ConjetNetworkEgressMode?

    private var publishedPortForwarder: DockerPublishedPortForwarder?

    public init() {}

    public func status(store: VMImageStore, backend: ConjetVMBackend = .hvfExperimental, nativeDocker: Bool = false) -> VMRuntimeStatus {
        if backend == .qemu {
            // A first boot may be downloading the disk. Status must stay
            // available while the lifecycle lock belongs to the start call.
            if operationLock.try() {
                defer { operationLock.unlock() }
                return qemuStatus(store, running: qemuRun?.isRunning == true, run: qemuRun)
            }
            return qemuStatus(store, running: progressSnapshot().state == .running)
        }
        if nativeDocker {
            operationLock.lock()
            defer { operationLock.unlock() }
            return nativeStatus(store: store)
        }
        if let hvfRun {
            if hvfRun.isRunning {
                if progressSnapshot().phase == "control-ready" {
                    reconcileDockerReadiness(eventWatcherState: publishedPortForwarder?.status().eventWatcherState)
                }
                return statusWithProgress(
                    store.status(state: .running, message: "\(backend.displayName) VM is running"),
                    backend: backend
                )
            }
            let result = hvfRun.resultSnapshot()
            publishedPortForwarder?.stop()
            publishedPortForwarder = nil
            _ = hvfRun.removeStoppedApplianceSocket()
            self.hvfRun = nil
            let message = result?.message ?? "\(backend.displayName) VM exited"
            return statusWithProgress(
                store.status(state: .stopped, message: message),
                backend: backend
            )
        }
        let snapshot = progressSnapshot()
        return statusWithProgress(
            store.status(state: snapshot.state, message: snapshot.message ?? "\(backend.displayName) VM is \(snapshot.state.rawValue)"),
            backend: backend
        )
    }

    private func nativeStatus(store: VMImageStore) -> VMRuntimeStatus {
        let snapshot = progressSnapshot()
        let running = nativeRun?.isRunning == true
        let state: VMRunState = running ? .running : snapshot.state == .running ? .stopped : snapshot.state
        return statusWithProgress(VMRuntimeStatus(
            state: state, backend: .hvfExperimental, configured: true,
            manifestPath: store.paths.config.path,
            dataDiskPath: store.paths.runDirectory.appendingPathComponent("native-data/volume.raw").path,
            serialLogPath: store.paths.logsDirectory.appendingPathComponent("native-boot.jsonl").path,
            dockerSocketPath: store.paths.dockerSocket.path,
            message: nativeRun?.diagnostic ?? snapshot.message ?? "Native Docker is \(state.rawValue)"
        ))
    }

    private func qemuStatus(_ store: VMImageStore, running: Bool, run: ManagedQEMUDocker? = nil) -> VMRuntimeStatus {
        let status = VMRuntimeStatus(
            state: running ? .running : .stopped, backend: .qemu,
            qemuAcceleration: running ? run?.acceleration : nil, configured: true,
            manifestPath: store.paths.config.path,
            dataDiskPath: store.paths.qemuDisk.path,
            serialLogPath: store.paths.qemuSerialLog.path,
            dockerSocketPath: store.paths.dockerSocket.path,
            message: run?.diagnostic ?? (running ? "QEMU Docker is running" : "QEMU Docker is stopped"),
            memory: run?.memoryStatus
        )
        return statusWithProgress(status)
    }

    public func networkStatus(config: ConjetConfig) -> ConjetNetworkStatus {
        if config.vmBackend == .qemu {
            let running: Bool
            if operationLock.try() {
                running = qemuRun?.isRunning == true
                operationLock.unlock()
            } else {
                running = progressSnapshot().state == .running
            }
            return ConjetNetworkStatus(
                bindPolicy: .secureLocal, proxyEngine: "lima", bridgeEngine: "lima-guestagent",
                tcpMode: "lima", udpMode: "lima", eventWatcherState: running ? "managed" : "stopped",
                vmNetworkMode: running ? "qemu-user" : "unavailable",
                messages: [running ? "Lima manages loopback port forwarding" : "QEMU is stopped"]
            )
        }
        if let publishedPortForwarder {
            var status = publishedPortForwarder.status()
            status.vmNetworkMode = activeNetworkEgressMode?.statusValue ?? "unavailable"
            return status
        }
        return ConjetNetworkStatus(
            bindPolicy: config.networkBindPolicy,
            proxyEngine: config.networkProxyEngine.rawValue,
            requestedBridgeEngine: config.networkBridgeEngine.rawValue,
            fallbackReason: "network proxy is not running",
            eventWatcherState: "stopped",
            capabilities: ConjetNetworkCapabilities(),
            vmNetworkMode: "unavailable",
            messages: ["network proxy is not running"]
        )
    }

    public func repairNetwork(config: ConjetConfig) -> ConjetNetworkStatus {
        if let publishedPortForwarder {
            publishedPortForwarder.repair()
            return networkStatus(config: config)
        }
        return networkStatus(config: config)
    }

    public func pruneCache(config: ConjetConfig) -> ConjetNetworkStatus {
        if let publishedPortForwarder {
            publishedPortForwarder.pruneCache()
            return networkStatus(config: config)
        }
        return networkStatus(config: config)
    }

    public func start(
        manifest: VMAssetManifest,
        config: ConjetConfig,
        store: VMImageStore,
        waitMode: VMStartWaitMode = .control
    ) throws -> VMRuntimeStatus {
        operationLock.lock()
        defer { operationLock.unlock() }

        guard config.vmBackend == .hvfExperimental, qemuRun == nil else {
            throw ConjetError.invalidArgument("Imported ARM64 boot assets require the Jetstream backend")
        }
        try config.validateHostCapacity(paths: store.paths)
        return try startJetstreamHVF(manifest: manifest, config: config, store: store, waitMode: waitMode)
    }

    public func startDockerVM(
        config: ConjetConfig, store: VMImageStore, buildExitReport: @escaping @Sendable (Bool) -> Void = { _ in }
    ) throws -> VMRuntimeStatus {
        if config.vmBackend != .qemu { return try startNativeDocker(config: config, store: store) }
        operationLock.lock()
        defer { operationLock.unlock() }
        try config.validateHostCapacity(paths: store.paths)
        guard nativeRun == nil, hvfRun == nil else {
            throw ConjetError.unavailable("Stop the current VM before switching to QEMU")
        }
        if let qemuRun, qemuRun.isRunning {
            return qemuStatus(store, running: true, run: qemuRun)
        }
        if let qemuRun, !qemuRun.stop() {
            throw ConjetError.unavailable("The previous QEMU session has not fully stopped")
        }
        progressLock.withLock { cancelQEMUBoot = false }
        setProgress(state: .starting, phase: "qemu-boot", message: "Preparing x86_64 Linux on QEMU", resetEvents: true)
        do {
            let run = try ManagedQEMUDocker(paths: store.paths, config: config)
            qemuRun = run
            try run.start(progress: { message in
                setProgress(state: .starting, phase: "qemu-download", message: message)
            }, checkCancellation: {
                if progressLock.withLock({ cancelQEMUBoot }) {
                    throw ConjetError.unavailable("QEMU startup cancelled")
                }
            })
            setProgress(state: .starting, phase: "qemu-boot", message: run.acceleration.message)
            try waitForDockerAPIReady(
                socketPath: store.paths.dockerSocket.path, timeoutSeconds: ManagedQEMUDocker.startTimeout,
                fastProbe: run.directBoot
            ) {
                guard !self.progressLock.withLock({ self.cancelQEMUBoot }) else {
                    throw ConjetError.unavailable("QEMU startup cancelled")
                }
                guard run.isRunning else {
                    throw ConjetError.unavailable(run.diagnostic ?? "QEMU exited before Docker was ready")
                }
                try run.checkHybridBoot()
            }
            try run.checkHybridBoot()
            run.recordReadyMemory(report: buildExitReport)
            let memory = run.usesDarwinReclaim ? "Darwin free-page reclamation" : "stock QEMU page reporting"
            let message = "QEMU x86_64 Docker API ready with \(memory). \(run.acceleration.message)"
            setProgress(state: .running, phase: "docker-ready", message: message)
            return qemuStatus(store, running: true, run: run)
        } catch {
            if qemuRun?.stop() == true { qemuRun = nil }
            setProgress(state: .error, phase: "qemu-boot", message: String(describing: error))
            throw error
        }
    }

    package func hybridContainerExited(report: @escaping @Sendable (Bool) -> Void) {
        // Skip events during boot or shutdown. Never queue them for a later VM.
        guard operationLock.try() else { return }
        defer { operationLock.unlock() }
        qemuRun?.containerExited(report: report)
    }

    public func startNativeDocker(config: ConjetConfig, store: VMImageStore) throws -> VMRuntimeStatus {
        operationLock.lock()
        defer { operationLock.unlock() }
        try config.validateHostCapacity(paths: store.paths)
        guard config.vmBackend == .hvfExperimental, qemuRun == nil else {
            throw ConjetError.invalidArgument("Native Docker requires the Jetstream HVF backend")
        }
        if nativeRun?.isRunning == true { return nativeStatus(store: store) }
        if let nativeRun, !nativeRun.stop() {
            throw ConjetError.unavailable("The previous native Docker session did not fully drain")
        }
        setProgress(state: .starting, phase: "native-boot", message: "Starting native Docker", resetEvents: true)
        let run = try ManagedNativeDocker(paths: store.paths, config: config)
        nativeRun = run
        do {
            try run.start()
            try waitForDockerAPIReady(socketPath: store.paths.dockerSocket.path, timeoutSeconds: 30, fastProbe: true) {
                guard run.isRunning else {
                    throw ConjetError.unavailable(run.diagnostic ?? "Native Docker exited before readiness")
                }
            }
            guard let memory = run.memoryControlSocketPath,
                  try ConjetCoreRustMemoryControlClient(socketPath: memory, timeoutSeconds: 3).metrics().ok else {
                throw ConjetError.unavailable("Native Docker Core memory controller did not respond")
            }
            setProgress(state: .running, phase: "docker-ready", message: "Native Docker API ready")
            return nativeStatus(store: store)
        } catch {
            if run.stop() { nativeRun = nil }
            setProgress(state: .error, phase: "native-boot", message: String(describing: error))
            throw error
        }
    }

    public func stop(store: VMImageStore, backend: ConjetVMBackend = .hvfExperimental) throws -> VMRuntimeStatus {
        progressLock.withLock { cancelQEMUBoot = true }
        operationLock.lock()
        defer { operationLock.unlock() }

        if let qemuRun {
            setProgress(state: .stopping, phase: "qemu-stop", message: "Stopping QEMU x86_64", resetEvents: true)
            guard qemuRun.stop() else {
                setProgress(state: .error, phase: "qemu-stop", message: "QEMU did not confirm guest shutdown")
                throw ConjetError.unavailable("QEMU did not confirm guest shutdown")
            }
            self.qemuRun = nil
            setProgress(state: .stopped, phase: "stopped", message: "QEMU stopped")
            return qemuStatus(store, running: false)
        }

        if let nativeRun {
            setProgress(state: .stopping, phase: "native-stop", message: "Stopping native Docker", resetEvents: true)
            guard nativeRun.stop() else {
                setProgress(state: .error, phase: "native-stop", message: "Native Docker did not confirm guest cleanup")
                throw ConjetError.unavailable("Native Docker did not confirm guest cleanup")
            }
            self.nativeRun = nil
            setProgress(state: .stopped, phase: "stopped", message: "Native Docker stopped")
            return nativeStatus(store: store)
        }

        if let hvfRun {
            setProgress(state: .stopping, phase: "rust-vmm-stop", message: "stopping Conjet Core Rust virtual machine", resetEvents: true)
            if let manifest = try? store.loadManifest() {
                hvfRun.rememberApplianceSocket(manifest.dockerSocketPath)
                try? DockerServiceQuiescer(socketPath: manifest.dockerSocketPath).quiesceForVMStop()
            }
            publishedPortForwarder?.stop()
            publishedPortForwarder = nil
            let stopped = hvfRun.stop(timeoutSeconds: 15)
            if !stopped {
                setProgress(state: .error, phase: "jetstream-stop", message: "timed out waiting for Jetstream HVF VM to stop")
                throw ConjetError.unavailable("timed out waiting for Jetstream HVF VM to stop")
            }
            guard hvfRun.removeStoppedApplianceSocket() else {
                setProgress(state: .error, phase: "rust-vmm-stop", message: "Retained Docker socket cleanup failed")
                throw ConjetError.unavailable("Retained Docker socket cleanup failed")
            }
            self.hvfRun = nil
            setProgress(state: .stopped, phase: "stopped", message: "Conjet Core Rust VM stopped")
            return statusWithProgress(
                store.status(state: .stopped, message: "Conjet Core Rust VM stopped"),
                backend: backend
            )
        }
        publishedPortForwarder?.stop()
        publishedPortForwarder = nil
        setProgress(state: .stopped, phase: "stopped", message: "Conjet Core Rust VM is not running", resetEvents: true)
        return statusWithProgress(
            store.status(state: .stopped, message: "Conjet Core Rust VM is not running"),
            backend: backend
        )
    }

    private func startJetstreamHVF(
        manifest: VMAssetManifest,
        config: ConjetConfig,
        store: VMImageStore,
        waitMode: VMStartWaitMode
    ) throws -> VMRuntimeStatus {
        if let hvfRun, hvfRun.isRunning {
            if waitMode == .docker {
                try waitForDockerAPIReady(socketPath: manifest.dockerSocketPath)
                hvfRun.rememberApplianceSocket(manifest.dockerSocketPath)
            }
            return statusWithProgress(
                manifest.runtimeStatus(
                    state: .running,
                    message: "Conjet Core Rust VM is already running",
                    manifestPath: store.paths.vmManifest.path
                ),
                backend: config.vmBackend
            )
        }
        if let hvfRun {
            _ = hvfRun.removeStoppedApplianceSocket()
            self.hvfRun = nil
            setProgress(
                state: .stopped,
                phase: "rust-vmm-exited",
                message: hvfRun.resultSnapshot()?.message ?? "previous Conjet Core Rust VM exited",
                resetEvents: true
            )
        }

        setProgress(
            state: .starting,
            phase: "rust-vmm-plan",
            message: "preparing Conjet Core Rust VMM runtime",
            resetEvents: true
        )
        do {
            try VMImageStore.validateJetstreamDirectKernelBootAssets(manifest)
        } catch {
            setProgress(state: .error, phase: "rust-vmm-plan", message: "invalid Conjet Core Rust VMM boot assets")
            throw error
        }
        let tool = ConjetCoreRustVMMTool.resolve()
        let memoryMiB = config.effectiveMemoryMiB
        let vcpus = config.effectiveVMCPUs
        let stdoutPath = manifest.serialLogPath.isEmpty
            ? store.paths.serialLog.path
            : manifest.serialLogPath
        let stderrPath = URL(fileURLWithPath: stdoutPath)
            .deletingPathExtension()
            .appendingPathExtension("rust-vmm.stderr.log")
            .path
        let rustMemorySocketPath = Self.rustMemorySocketPath(dockerSocketPath: manifest.dockerSocketPath)
        let rustMemoryControlSocketPath = Self.rustMemoryControlSocketPath(dockerSocketPath: manifest.dockerSocketPath)
        try? FileManager.default.removeItem(atPath: manifest.dockerSocketPath)
        try? FileManager.default.removeItem(atPath: rustMemorySocketPath)
        try? FileManager.default.removeItem(atPath: rustMemoryControlSocketPath)
        var commandArguments = [
            "boot",
            "--manifest", store.paths.vmManifest.path,
            "--memory-mib", "\(memoryMiB)",
            "--cpus", "\(vcpus)",
            "--max-exits", "\(UInt64.max)",
            "--max-runtime-ms", "0",
            "--host-tick-ms", "25",
            "--require-docker-ready",
            "--docker-probe-timeout-ms", "\(Int(Self.managedHVFReadinessTimeoutSeconds() * 1_000))",
            "--hold-after-ready-forever",
            "--memory-control-socket", rustMemoryControlSocketPath,
            "--json"
        ]
        if tool.path == "/usr/bin/env" {
            commandArguments.insert("jetstream", at: 0)
        }
        let runtimeEnvironment = try Self.networkEnvironment(
            config: config, environment: Self.rustMemoryEnvironment(config: config)
        )
        activeNetworkEgressMode = ConjetNetworkEgressMode(rawValue: runtimeEnvironment["CONJET_NETWORK_EGRESS"] ?? "")
        let managedRun = try ConjetCoreRustVMMRun(
            executable: tool.path,
            arguments: commandArguments,
            stdoutPath: stdoutPath,
            stderrPath: stderrPath,
            environment: runtimeEnvironment
        )
        hvfRun = managedRun

        setProgress(
            state: .starting,
            phase: "rust-vmm-start",
            message: "starting Conjet Core Rust VMM (\(memoryMiB) MiB, \(vcpus) vCPU, \(tool.source))"
        )
        try managedRun.start()
        try assertRustVMMStillRunning(managedRun)

        do {
            if waitMode == .docker {
                try waitForDockerAPIReady(
                    socketPath: manifest.dockerSocketPath,
                    timeoutSeconds: Self.managedHVFReadinessTimeoutSeconds(),
                    livenessCheck: { try self.assertRustVMMStillRunning(managedRun) }
                )
                managedRun.rememberApplianceSocket(manifest.dockerSocketPath)
                startRustPublishedPortForwarder(manifest: manifest, config: config)
                _ = waitForRustCoreMemoryController(
                    memorySocketPath: rustMemorySocketPath,
                    controlSocketPath: rustMemoryControlSocketPath
                )
                let message = "Conjet Core Rust VM started; Docker API ready"
                setProgress(state: .running, phase: "docker-ready", message: message)
                return statusWithProgress(
                    manifest.runtimeStatus(
                        state: .running,
                        message: message,
                        manifestPath: store.paths.vmManifest.path
                    ),
                    backend: config.vmBackend
                )
            }
            startRustPublishedPortForwarder(manifest: manifest, config: config)
            _ = waitForRustCoreMemoryController(
                memorySocketPath: rustMemorySocketPath,
                controlSocketPath: rustMemoryControlSocketPath
            )
            try assertRustVMMStillRunning(managedRun)
            let message = "Conjet Core Rust VM started; Docker API is warming asynchronously"
            setProgress(state: .running, phase: "control-ready", message: message)
            return statusWithProgress(
                manifest.runtimeStatus(
                    state: .running,
                    message: message,
                    manifestPath: store.paths.vmManifest.path
                ),
                backend: config.vmBackend
            )
        } catch {
            let initialResult = managedRun.resultSnapshot()
            _ = managedRun.stop(timeoutSeconds: 15)
            let result = initialResult ?? managedRun.resultSnapshot()
            try? FileManager.default.removeItem(atPath: manifest.dockerSocketPath)
            try? FileManager.default.removeItem(atPath: rustMemorySocketPath)
            try? FileManager.default.removeItem(atPath: rustMemoryControlSocketPath)
            hvfRun = nil
            setProgress(
                state: .error,
                phase: "rust-vmm-start",
                message: result?.message ?? "timed out waiting for Conjet Core Rust VM Docker readiness"
            )
            throw error
        }
    }

    private func startRustPublishedPortForwarder(
        manifest: VMAssetManifest,
        config: ConjetConfig
    ) {
        publishedPortForwarder?.stop()
        publishedPortForwarder = nil

        let baseConnector = UnixSocketGuestConnectionConnector(
            socketPath: manifest.dockerSocketPath,
            timeoutSeconds: 3
        )
        let retryingConnector = RetryingGuestConnectionConnector(
            base: baseConnector,
            timeoutSeconds: 10,
            intervalSeconds: 0.2
        )
        let capabilities = waitForRustBridgeProxyCapabilities(connector: retryingConnector, timeoutSeconds: 30)
        guard capabilities.tcpProxy || capabilities.udpProxy else {
            setProgress(
                state: .starting,
                phase: "port-forwarder",
                message: "published port forwarder unavailable: guest bridge does not advertise TCP/UDP proxy"
            )
            return
        }

        let connector: any GuestConnectionConnector
        if capabilities.lazyUpstream {
            connector = PooledGuestConnectionConnector(
                base: retryingConnector,
                capacity: 16,
                refillDelaySeconds: 0.05
            )
        } else {
            connector = retryingConnector
        }

        let bridgeFallbackReason = Self.bridgeFallbackReason(requested: config.networkBridgeEngine, capabilities: capabilities)
        let forwarder = DockerPublishedPortForwarder(
            socketPath: manifest.dockerSocketPath,
            connector: connector,
            policy: ConjetPortPolicy(
                bindPolicy: config.networkBindPolicy,
                lanAllowedCIDRs: config.networkLANAllowedCIDRs,
                lanAllowedPorts: config.networkLANAllowedPorts
            ),
            proxyEngine: config.networkProxyEngine,
            capabilities: capabilities.conjetNetworkCapabilities,
            requestedBridgeEngine: config.networkBridgeEngine,
            bridgeFallbackReason: bridgeFallbackReason,
            energyMode: config.energyMode,
            successfulConnectionHandler: { _ in },
            activityHandler: { _ in }
        )
        setProgress(state: .starting, phase: "port-forwarder", message: "starting published port forwarder")
        forwarder.start()
        publishedPortForwarder = forwarder
    }

    private func waitForRustBridgeProxyCapabilities(
        connector: any GuestConnectionConnector,
        timeoutSeconds: TimeInterval
    ) -> GuestBridgeCapabilities {
        let deadline = Date().addingTimeInterval(max(0, timeoutSeconds))
        var latest = GuestBridgeCapabilities()
        while true {
            latest = GuestBridgeCapabilityProbe.capabilities(connector: connector, timeoutSeconds: 2)
            if latest.tcpProxy || latest.udpProxy || Date() >= deadline {
                return latest
            }
            Thread.sleep(forTimeInterval: 0.2)
        }
    }

    private static func bridgeFallbackReason(
        requested: ConjetNetworkBridgeEngine,
        capabilities: GuestBridgeCapabilities
    ) -> String? {
        guard requested != .auto else { return nil }
        let active = capabilities.bridgeEngine ?? "python-legacy"
        guard active != requested.rawValue else { return nil }
        if requested == .conjetNetdC {
            return "requested conjet-netd-c but active bridge is \(active); rebuild/import a Conjet Core image with /usr/local/sbin/conjet-netd or set the guest bridge engine"
        }
        return "requested \(requested.rawValue) but active bridge is \(active)"
    }

    private func assertRustVMMStillRunning(_ run: ConjetCoreRustVMMRun) throws {
        if let result = run.resultSnapshot() {
            throw ConjetError.unavailable(result.message)
        }
    }

    static func rustMemoryEnvironment(
        config: ConjetConfig,
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) -> [String: String] {
        let policy = config.memoryPolicy
        var result = environment
        // Explicit diagnostic overrides take precedence. The Rust controller
        // retains its service reserve, learning and pressure safety limits.
        let defaults = [
            "CONJET_MEM_CORE_IDLE_TARGET_MIB": String(policy.idleMemoryReclaimTargetMiB),
            "CONJET_MEM_CORE_IDLE_DWELL_MS": String(max(1, Int(policy.idleMemoryReclaimDwellSeconds * 1_000))),
            "CONJET_MEM_CORE_SERVICE_SHRINK_STEP_MIB": String(policy.dynamicMemoryShrinkStepMiB)
        ]
        for (key, value) in defaults where result[key] == nil {
            result[key] = value
        }
        return result
    }

    static func networkEnvironment(
        config: ConjetConfig,
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) throws -> [String: String] {
        var result = environment
        let requested = result["CONJET_NETWORK_EGRESS"] ?? config.networkEgressMode.rawValue
        guard ConjetNetworkEgressMode(rawValue: requested) != nil else {
            throw ConjetError.invalidArgument("CONJET_NETWORK_EGRESS must be host or vmnet")
        }
        result["CONJET_NETWORK_EGRESS"] = requested
        return result
    }

    static func managedHVFReadinessTimeoutSeconds(environment: [String: String] = ProcessInfo.processInfo.environment) -> TimeInterval {
        let keys = [
            "CONJET_JETSTREAM_HVF_READINESS_TIMEOUT_SECONDS",
            "CONJET_HVF_READINESS_TIMEOUT_SECONDS"
        ]
        for key in keys {
            guard let raw = environment[key]?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !raw.isEmpty,
                  let value = TimeInterval(raw),
                  value >= 30 else {
                continue
            }
            return value
        }
        return 600
    }

    static func rustMemorySocketPath(dockerSocketPath: String) -> String {
        rustUnixSocketPath(dockerSocketPath: dockerSocketPath, basename: "memory.sock")
    }

    static func rustMemoryControlSocketPath(dockerSocketPath: String) -> String {
        rustUnixSocketPath(dockerSocketPath: dockerSocketPath, basename: "rust-memory-control.sock")
    }

    private static func rustUnixSocketPath(dockerSocketPath: String, basename: String) -> String {
        let preferred = URL(fileURLWithPath: dockerSocketPath)
            .deletingLastPathComponent()
            .appendingPathComponent(basename)
            .path
        guard preferred.utf8CString.count > unixSocketPathCapacity else {
            return preferred
        }
        let digest = stableDigestHex(dockerSocketPath)
        return URL(fileURLWithPath: "/tmp", isDirectory: true)
            .appendingPathComponent("conjet-\(digest)", isDirectory: true)
            .appendingPathComponent(basename)
            .path
    }

    private static var unixSocketPathCapacity: Int { 104 }

    private static func stableDigestHex(_ value: String) -> String {
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        for byte in value.utf8 {
            hash ^= UInt64(byte)
            hash &*= 0x0000_0100_0000_01b3
        }
        return String(format: "%016llx", hash)
    }

    static func memoryReclaimVMIsRunning(
        hvfRunIsRunning: Bool,
        virtualizationState: VMRunState?
    ) -> Bool {
        hvfRunIsRunning || virtualizationState == .running
    }

    public func reclaimIdleMemory(
        config: ConjetConfig,
        store: VMImageStore,
        reason: String = "manual",
        timeoutSeconds: TimeInterval = 12
    ) throws -> VMRuntimeStatus {
        operationLock.lock()
        defer { operationLock.unlock() }

        if config.vmBackend == .qemu {
            return qemuStatus(store, running: qemuRun?.isRunning == true, run: qemuRun)
        }
        guard hvfRun?.isRunning == true else {
            return statusWithProgress(
                store.status(state: .stopped, message: "\(config.vmBackend.displayName) VM is not running"),
                backend: config.vmBackend
            )
        }

        setProgress(
            state: .running,
            phase: "memory-reclaim",
            message: "reclaiming idle guest memory (\(reason))"
        )

        setProgress(
            state: .running,
            phase: "ready",
            message: "Jetstream owns idle memory reclaim; no host-side target change"
        )
        return statusWithProgress(
            store.status(
                state: .running,
                message: "Jetstream owns idle memory reclaim; no host-side target change"
            ),
            backend: config.vmBackend
        )
    }

    private func waitForDockerAPIReady(
        socketPath: String,
        timeoutSeconds: TimeInterval = 45,
        fastProbe: Bool = false,
        livenessCheck: (() throws -> Void)? = nil
    ) throws {
        setProgress(state: .starting, phase: "docker-ready", message: "waiting for Conjet Docker API readiness")
        let probe = DockerSocketReadinessProbe(socketPath: socketPath)
        // Native and direct boot make the socket available within seconds.
        var schedule = StartupProbeSchedule(timeout: timeoutSeconds, local: fastProbe)
        repeat {
            try livenessCheck?()
            if probe.isReady(timeoutSeconds: min(1, max(0.1, schedule.remaining))) {
                setProgress(state: .starting, phase: "docker-ready", message: "Conjet Docker API ready")
                return
            }
            guard let delay = schedule.nextDelay() else { break }
            Thread.sleep(forTimeInterval: delay)
        } while schedule.remaining > 0
        try livenessCheck?()
        throw ConjetError.unavailable("timed out waiting \(Int(timeoutSeconds))s for Conjet Docker API readiness")
    }

    private func waitForRustCoreMemoryController(
        memorySocketPath: String,
        controlSocketPath: String
    ) -> Bool {
        setProgress(state: .starting, phase: "dynamic-memory", message: "verifying Jetstream memory telemetry")
        let metricsClient = GuestMemoryMetricsClient(
            connector: RetryingGuestConnectionConnector(
                base: UnixSocketGuestConnectionConnector(socketPath: memorySocketPath, timeoutSeconds: 3),
                timeoutSeconds: 8,
                intervalSeconds: 0.5
            )
        )
        do {
            let deadline = Date().addingTimeInterval(60)
            var lastError: Error?
            repeat {
                do {
                    _ = try metricsClient.snapshot()
                    _ = try ConjetCoreRustMemoryControlClient(socketPath: controlSocketPath).metrics()
                    setProgress(state: .starting, phase: "dynamic-memory", message: "Jetstream memory controller enabled")
                    return true
                } catch {
                    lastError = error
                    Thread.sleep(forTimeInterval: 0.5)
                }
            } while Date() < deadline
            throw lastError ?? ConjetError.unavailable("timed out waiting for Jetstream memory telemetry")
        } catch {
            setProgress(state: .starting, phase: "dynamic-memory", message: "Jetstream memory telemetry unavailable: \(error)")
            return false
        }
    }


    private func progressSnapshot() -> (state: VMRunState, phase: String?, message: String?, events: [VMRuntimeEvent]) {
        progressLock.lock()
        defer { progressLock.unlock() }
        return (state, phase, events.last?.message, events)
    }

    func reconcileDockerReadiness(eventWatcherState: String?) {
        // The existing event stream already proves the API answered. Avoid a new
        // readiness poll on every status request, and never overwrite stop/error.
        progressLock.lock()
        defer { progressLock.unlock() }
        guard state == .running, phase == "control-ready", eventWatcherState == "connected" else { return }
        phase = "docker-ready"
        events.append(VMRuntimeEvent(phase: "docker-ready", message: "Conjet Core Rust VM started; Docker API ready"))
        if events.count > maxEventCount {
            events.removeFirst(events.count - maxEventCount)
        }
    }

    private func statusWithProgress(_ status: VMRuntimeStatus, backend: ConjetVMBackend? = nil) -> VMRuntimeStatus {
        let snapshot = progressSnapshot()
        var enriched = status
        if let backend {
            enriched.backend = backend
        }
        enriched.phase = snapshot.phase
        enriched.events = snapshot.events
        switch snapshot.state {
        case .starting, .stopping, .error:
            enriched.state = snapshot.state
            if let message = snapshot.message {
                enriched.message = message
            }
        default:
            if let message = snapshot.message, status.state == snapshot.state {
                enriched.message = message
            }
        }
        if enriched.state == .unconfigured {
            enriched.phase = nil
            enriched.events = []
        }
        return enriched
    }

    private func setProgress(
        state: VMRunState,
        phase: String,
        message: String,
        resetEvents: Bool = false
    ) {
        progressLock.lock()
        self.state = state
        self.phase = phase
        if resetEvents {
            events.removeAll(keepingCapacity: true)
        }
        events.append(VMRuntimeEvent(phase: phase, message: message))
        if events.count > maxEventCount {
            events.removeFirst(events.count - maxEventCount)
        }
        progressLock.unlock()
    }
}
extension VirtualMachineController: @unchecked Sendable {}


private final class AsyncErrorBox: @unchecked Sendable {
    private let lock = NSLock()
    private var error: Error?

    func set(_ error: Error?) {
        lock.lock()
        self.error = error
        lock.unlock()
    }

    func get() -> Error? {
        lock.lock()
        let value = error
        lock.unlock()
        return value
    }
}
