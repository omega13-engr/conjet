import ConjetCore
import Darwin
import Foundation

/// Lima forwards dockerd to a private socket. The public endpoint receives
/// the original local peer, so Docker labels cannot supply host authority.
final class QEMUProjectBinds {
    private let process = Process()
    private let lifetime = Pipe()
    private let finished = DispatchGroup()

    // File traffic goes directly to a bounded set of private virtio ports.
    // Never interpolate shellwords or QEMU option syntax from a profile path.
    static func transport(_ paths: ConjetPaths, _ config: ConjetConfig) -> String {
        let root = paths.qemuDirectory.path
        guard config.enableHostMounts, root.utf8.count + 11 < 104,
              root.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || "/_-.".contains($0)) }) else { return "" }
        var arguments = " -device virtio-serial-pci,id=cjb,max_ports=5"
        for index in 0..<4 {
            arguments += " -chardev socket,id=cjb\(index),path=\(root)/b\(index).sock,server=on,wait=off"
            arguments += " -device virtserialport,bus=cjb.0,nr=\(index+1),chardev=cjb\(index),name=conjet.bind.\(index)"
        }
        return arguments
    }

    static func backend(_ paths: ConjetPaths, _ config: ConjetConfig) -> URL {
        config.enableHostMounts ? paths.runDirectory.appendingPathComponent("q.sock") : paths.dockerSocket
    }

    init(paths: ConjetPaths, config: ConjetConfig, environment: [String: String]) throws {
        guard let tools = AMD64Appliance.bundledDirectory?.deletingLastPathComponent()
            .appendingPathComponent("ConjetCoreVMM") else {
            throw ConjetError.unavailable("The QEMU project mount tools are missing")
        }
        var arguments = ["--qemu-binds", "--listen", paths.dockerSocket.path,
                         "--native", Self.backend(paths, config).path]
        if config.enableRemovableHostMounts { arguments.append("--removable") }
        for folder in try ConjetSharedDirectory.validated(config.sharedDirectories) {
            arguments += ["--shared", folder.path]
            let physical = try ManagedNativeDocker.canonicalDirectory(URL(fileURLWithPath: folder.path)).path
            if physical != folder.path { arguments += ["--shared", physical] }
        }
        process.executableURL = tools.appendingPathComponent("conjet-buildkit-bridge")
        process.arguments = arguments
        process.environment = environment
        process.standardInput = lifetime
        process.standardOutput = FileHandle.nullDevice
        let fd = Darwin.open(paths.logsDirectory.appendingPathComponent("project-binds.log").path,
                             O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK, 0o600)
        guard fd >= 0 else { throw ConjetError.unavailable("Cannot open QEMU mount diagnostics") }
        process.standardError = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        finished.enter()
        process.terminationHandler = { [finished] _ in finished.leave() }
        do { try process.run() } catch {
            finished.leave()
            throw error
        }
    }

    var isRunning: Bool { process.isRunning }

    func finish() -> Bool {
        try? lifetime.fileHandleForWriting.close()
        if finished.wait(timeout: .now() + 2) == .success { return true }
        if process.isRunning { process.terminate() }
        return finished.wait(timeout: .now() + 2) == .success
    }

    deinit { try? lifetime.fileHandleForWriting.close() }
}
