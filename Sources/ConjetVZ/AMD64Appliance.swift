import ConjetCore
import CryptoKit
import Darwin
import Foundation

/// A boot pair belongs to one disk. Lima copies both files during first
/// provisioning and subsequently boots its own kernel and writable disk.
struct AMD64Appliance {
    struct Manifest: Codable, Equatable {
        let schema: Int
        let imageSHA256: String
        let kernelSHA256: String

        var valid: Bool {
            schema == 1 && [imageSHA256, kernelSHA256].allSatisfy(AMD64Appliance.validSHA256)
        }
    }

    static let commandLine = "root=/dev/vda rootfstype=ext4 rw rootwait console=ttyS0,115200 quiet panic=-1 "
        + "net.ifnames=0 page_reporting.report_delay_ms=150 init=/usr/local/sbin/conjet-amd64-init"
    static let directoryName = "ConjetCoreAMD64"
    static let imageName = "conjet-core-amd64.raw.gz"
    static let kernelName = "bzImage"
    static let manifestName = "conjet-core-amd64.json"
    let directory: URL
    let manifest: Manifest

    static func validSHA256(_ value: String) -> Bool {
        value.utf8.count == 64 && value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    static var bundledDirectory: URL? {
        Bundle.main.executableURL.map { directory(for: $0.resolvingSymlinksInPath()) }
    }

    static func directory(for executable: URL) -> URL {
        var tools = executable.deletingLastPathComponent()
        // Both app entry points use the same signed resources.
        let helper = "/Contents/Library/LoginItems/Conjet Menu Bar.app/Contents/Resources/ConjetTools"
        if tools.path.hasSuffix(".app" + helper) {
            tools = URL(fileURLWithPath: String(tools.path.dropLast(helper.count)), isDirectory: true)
                .appendingPathComponent("Contents/Resources/ConjetTools", isDirectory: true)
        }
        return tools.appendingPathComponent(directoryName, isDirectory: true)
    }

    static func controller(paths: ConjetPaths, bundle: URL? = bundledDirectory) throws -> String? {
        guard let bundle, try attributes(bundle) != nil else { return nil }
        if try hasExistingStorage(paths: paths),
           try attributes(paths.qemuDirectory.appendingPathComponent(manifestName)) == nil { return nil }
        try check(bundle, limit: 0, directory: true)
        let bin = bundle.appendingPathComponent("bin", isDirectory: true)
        try check(bin, limit: 0, directory: true)
        let tool = bin.appendingPathComponent("limactl")
        try check(tool, limit: 128 << 20)
        guard FileManager.default.isExecutableFile(atPath: tool.path) else {
            throw ConjetError.unavailable("Conjet Core AMD64 controller is not executable")
        }
        return tool.path
    }

    // Older Lima instances may still need its migration from diffdisk to
    // disk. Keep the firmware path even if only their configuration remains.
    static func hasExistingStorage(paths: ConjetPaths) throws -> Bool {
        if try ManagedQEMUDocker.hasDisk(paths: paths) { return true }
        for name in ["lima.yaml", "diffdisk", "basedisk", "image", "iso"] {
            if try attributes(paths.qemuInstance.appendingPathComponent(name)) != nil { return true }
        }
        return false
    }

    var image: [String: Any] {
        [
            "arch": "x86_64", "location": directory.appendingPathComponent(Self.imageName).path,
            "digest": "sha256:\(manifest.imageSHA256)",
            "kernel": [
                "location": directory.appendingPathComponent(Self.kernelName).path,
                "digest": "sha256:\(manifest.kernelSHA256)", "cmdline": Self.commandLine,
            ],
        ]
    }

    static func attributes(_ url: URL) throws -> stat? {
        var info = stat()
        if lstat(url.path, &info) == 0 { return info }
        if errno == ENOENT { return nil }
        throw ConjetError.filesystem("Cannot inspect Conjet Core AMD64 asset \(url.lastPathComponent)")
    }

    static func check(_ url: URL, limit: Int64, directory: Bool = false) throws {
        guard let info = try attributes(url),
              info.st_mode & S_IFMT == (directory ? S_IFDIR : S_IFREG),
              info.st_uid == geteuid() || info.st_uid == 0,
              info.st_mode & 0o022 == 0,
              directory || (info.st_size > 0 && info.st_size <= limit)
        else { throw ConjetError.filesystem("Missing or unsafe Conjet Core AMD64 asset \(url.lastPathComponent)") }
    }

    private static func read(_ url: URL) throws -> Manifest {
        try check(url, limit: 4096)
        let pin = try JSONDecoder().decode(Manifest.self, from: Data(contentsOf: url))
        guard pin.valid else { throw ConjetError.decoding("Invalid Conjet Core AMD64 boot manifest") }
        return pin
    }

    static func resolve(paths: ConjetPaths, diskExists: Bool, bundle: URL? = bundledDirectory) throws -> Self? {
        let marker = paths.qemuDirectory.appendingPathComponent(manifestName)
        let kernel = paths.qemuInstance.appendingPathComponent("kernel")
        let cmdline = paths.qemuInstance.appendingPathComponent("kernel.cmdline")
        let initrd = paths.qemuInstance.appendingPathComponent("initrd")
        guard try attributes(initrd) == nil else {
            throw ConjetError.filesystem("Unexpected initrd in a managed AMD64 profile")
        }
        let marked = try attributes(marker) != nil
        if marked && !diskExists {
            throw ConjetError.filesystem("Missing Conjet Core AMD64 profile disk. Refusing to replace it.")
        }
        if diskExists && marked {
            let pin = try read(marker)
            try check(kernel, limit: 64 << 20)
            try check(cmdline, limit: 4096)
            guard try String(contentsOf: cmdline, encoding: .utf8) == commandLine,
                  try ConjetRootFSClosureCache.sha256Hex(fileURL: kernel) == pin.kernelSHA256 else {
                throw ConjetError.decoding("Conjet Core AMD64 kernel or boot settings changed. Disk preserved.")
            }
            return Self(directory: bundle ?? paths.qemuDirectory, manifest: pin)
        }
        guard try attributes(kernel) == nil, try attributes(cmdline) == nil else {
            throw ConjetError.filesystem("Unpaired AMD64 boot files. Refusing to change the profile disk.")
        }
        // Never inject a direct kernel into an existing firmware-booted disk.
        if try diskExists || hasExistingStorage(paths: paths) { return nil }
        guard let bundle, try attributes(bundle) != nil else { return nil }
        try check(bundle, limit: 0, directory: true)
        let pin = try read(bundle.appendingPathComponent(manifestName))
        for (name, hash, maximum) in [(imageName, pin.imageSHA256, 2 << 30), (kernelName, pin.kernelSHA256, 64 << 20)] {
            let url = bundle.appendingPathComponent(name)
            try check(url, limit: Int64(maximum))
            guard try ConjetRootFSClosureCache.sha256Hex(fileURL: url) == hash else {
                throw ConjetError.decoding("Conjet Core AMD64 checksum mismatch for \(name)")
            }
        }
        return Self(directory: bundle, manifest: pin)
    }

    /// Commit the pin only once the profile and launch specification validate.
    func pinNewDisk(paths: ConjetPaths) throws {
        let marker = paths.qemuDirectory.appendingPathComponent(Self.manifestName)
        try JSONEncoder().encode(manifest).write(to: marker, options: .withoutOverwriting)
    }

    // Lima 2.3 computes its 9p tag from the physical and guest paths.
    // Keep paths as data even if the host name contains shell punctuation.
    static func bootData(mounts: [[String: Any]], hybrid: Bool, memoryMiB: Int) throws -> String {
        var data = hybrid ? "hybrid \(max(8, memoryMiB / 8))\n" : "tcg\n"
        for mount in mounts {
            guard let source = mount["location"] as? String, let guest = mount["mountPoint"] as? String,
                  let writable = mount["writable"] as? Bool, guest.hasPrefix("/"),
                  !guest.contains("\n"), !guest.contains("\r") else {
                throw ConjetError.invalidArgument("Invalid Conjet Core AMD64 share")
            }
            let hash = SHA256.hash(data: Data("\(source):\(guest)".utf8))
            let tag = hash.prefix(8).map { String(format: "%02x", $0) }.joined()
            let path = Data(guest.utf8).base64EncodedString()
            data += "share lima-\(tag) \(writable ? "rw" : "ro") \(path)\n"
        }
        return data
    }
}
