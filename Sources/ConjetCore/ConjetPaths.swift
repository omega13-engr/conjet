import Darwin
import Foundation

public struct ConjetPaths: Codable, Equatable, Sendable {
    public var profileName: String
    public var rootHome: URL
    public var home: URL
    public var config: URL
    public var runDirectory: URL
    public var socket: URL
    public var logsDirectory: URL
    public var daemonLog: URL
    public var stateDirectory: URL
    public var vmDirectory: URL
    public static let qemuImageName = "ubuntu-24.04-minimal-cloudimg-amd64-docker.raw.gz"
    public var qemuDirectory: URL { vmDirectory.appendingPathComponent("qemu", isDirectory: true) }
    public var qemuInstance: URL { qemuDirectory.appendingPathComponent("x", isDirectory: true) }
    public var qemuDisk: URL { qemuInstance.appendingPathComponent("disk") }
    public var qemuSerialLog: URL { qemuInstance.appendingPathComponent("serial.log") }
    public var vmManifest: URL
    public var bootstrapShare: URL
    public var serialLog: URL
    public var dockerSocket: URL

    public init(home: URL) {
        self.init(home: home, profileName: "default")
    }

    public init(home: URL, profileName: String) {
        let safeProfileName = Self.safeProfileName(profileName)
        let profileHome = safeProfileName == "default"
            ? home
            : home.appendingPathComponent("profiles", isDirectory: true)
                .appendingPathComponent(safeProfileName, isDirectory: true)
        self.profileName = safeProfileName
        self.rootHome = home
        self.home = profileHome
        self.config = profileHome.appendingPathComponent("config.toml")
        self.runDirectory = profileHome.appendingPathComponent("run")
        self.socket = Self.resolvedUnixSocketURL(
            preferred: runDirectory.appendingPathComponent("conjetd.sock"),
            profileHome: profileHome,
            basename: "conjetd.sock"
        )
        self.logsDirectory = profileHome.appendingPathComponent("logs")
        self.daemonLog = logsDirectory.appendingPathComponent("conjetd.log")
        self.stateDirectory = profileHome.appendingPathComponent("state")
        self.vmDirectory = stateDirectory.appendingPathComponent("vm", isDirectory: true)
        self.vmManifest = vmDirectory.appendingPathComponent("manifest.json")
        self.bootstrapShare = vmDirectory.appendingPathComponent("bootstrap", isDirectory: true)
        self.serialLog = logsDirectory.appendingPathComponent("vm-serial.log")
        self.dockerSocket = Self.resolvedUnixSocketURL(
            preferred: runDirectory.appendingPathComponent("docker.sock"),
            profileHome: profileHome,
            basename: "docker.sock"
        )
    }

    public static func `default`(
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) -> ConjetPaths {
        let profileName = environment["CONJET_PROFILE"] ?? "default"
        if let override = environment["CONJET_HOME"], !override.isEmpty {
            return ConjetPaths(home: URL(fileURLWithPath: override, isDirectory: true), profileName: profileName)
        }
        let home = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".conjet", isDirectory: true)
        return ConjetPaths(home: home, profileName: profileName)
    }

    public func ensureBaseDirectories() throws {
        let manager = FileManager.default
        let socketDirectory = socket.deletingLastPathComponent()
        let dockerSocketDirectory = dockerSocket.deletingLastPathComponent()
        for directory in [home, logsDirectory, stateDirectory, vmDirectory, bootstrapShare] {
            try manager.createDirectory(at: directory, withIntermediateDirectories: true)
        }
        for directory in Set([runDirectory, socketDirectory, dockerSocketDirectory]) {
            try manager.createDirectory(
                at: directory,
                withIntermediateDirectories: true,
                attributes: [.posixPermissions: 0o700]
            )
            // Older profiles created run with the default umask. Listener cleanup
            // requires a private parent, including on the first start after upgrade.
            try Self.ensurePrivateSocketDirectory(directory)
        }
    }

    private static func ensurePrivateSocketDirectory(_ directory: URL) throws {
        let fd = Darwin.open(directory.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        defer { Darwin.close(fd) }
        var metadata = stat()
        guard fstat(fd, &metadata) == 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        guard metadata.st_uid == geteuid() else {
            throw ConjetError.socket("Socket directory is owned by another user: \(directory.path)")
        }
        if metadata.st_mode & 0o077 != 0, fchmod(fd, 0o700) != 0 {
            throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
        }
    }

    public static func isValidProfileName(_ profileName: String) -> Bool {
        safeProfileName(profileName) == profileName && !profileName.isEmpty
    }

    public static func safeProfileName(_ profileName: String) -> String {
        let trimmed = profileName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "default" }
        let allowed = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-")
        guard trimmed.unicodeScalars.allSatisfy({ allowed.contains($0) }),
              !trimmed.contains(".."),
              !trimmed.hasPrefix(".") else {
            return "default"
        }
        return trimmed
    }

    private static func resolvedUnixSocketURL(preferred: URL, profileHome: URL, basename: String) -> URL {
        let preferredPath = preferred.path
        guard preferredPath.utf8CString.count > unixSocketPathCapacity else {
            return preferred
        }
        let digest = stableDigestHex(profileHome.standardizedFileURL.path)
        return URL(fileURLWithPath: "/tmp", isDirectory: true)
            .appendingPathComponent("conjet-\(digest)", isDirectory: true)
            .appendingPathComponent(basename)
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
}
