import Darwin
import Foundation

/// Identity of the Docker listener published by the retained VMM.
struct RetainedApplianceSocket {
    private struct Identity: Equatable {
        let device: dev_t
        let inode: ino_t
        let birthSeconds: Int
        let birthNanoseconds: Int
    }

    private enum Probe: Equatable {
        case listener(pid_t)
        case refused
        case unverified
    }

    private let path: String
    private let identity: Identity

    static func capture(path: String, processID: pid_t) -> Self? {
        let parent = URL(fileURLWithPath: path).deletingLastPathComponent().path
        var metadata = stat()
        guard processID > 0, lstat(parent, &metadata) == 0,
              metadata.st_mode & S_IFMT == S_IFDIR,
              metadata.st_uid == geteuid(), metadata.st_mode & 0o077 == 0,
              let identity = identity(at: path),
              probe(path) == .listener(processID), Self.identity(at: path) == identity else {
            return nil
        }
        return Self(path: path, identity: identity)
    }

    func removeIfStale() -> Bool {
        // A replacement belongs to another listener or owner. This record has
        // no authority over it, even if the replacement is itself stale.
        var metadata = stat()
        guard lstat(path, &metadata) == 0 else { return errno == ENOENT }
        guard Self.identity(for: metadata) == identity else { return true }
        guard Self.probe(path) == .refused else { return false }
        guard lstat(path, &metadata) == 0 else { return errno == ENOENT }
        guard Self.identity(for: metadata) == identity else { return true }
        return Darwin.unlink(path) == 0 || errno == ENOENT
    }

    private static func identity(at path: String) -> Identity? {
        var metadata = stat()
        guard lstat(path, &metadata) == 0 else { return nil }
        return Self.identity(for: metadata)
    }

    private static func identity(for metadata: stat) -> Identity? {
        guard metadata.st_mode & S_IFMT == S_IFSOCK, metadata.st_uid == geteuid(),
              metadata.st_nlink == 1, metadata.st_mode & 0o077 == 0 else { return nil }
        return Identity(device: metadata.st_dev, inode: metadata.st_ino,
                        birthSeconds: metadata.st_birthtimespec.tv_sec,
                        birthNanoseconds: metadata.st_birthtimespec.tv_nsec)
    }

    private static func probe(_ path: String) -> Probe {
        let socket = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard socket >= 0 else { return .unverified }
        defer { Darwin.close(socket) }
        guard fcntl(socket, F_SETFL, O_NONBLOCK) == 0 else { return .unverified }
        return (try? withUnixSocketAddress(path: path) { address, length -> Probe in
            guard Darwin.connect(socket, address, length) == 0 else {
                return errno == ECONNREFUSED ? .refused : .unverified
            }
            var pid: pid_t = 0
            var size = socklen_t(MemoryLayout<pid_t>.size)
            guard getsockopt(socket, SOL_LOCAL, LOCAL_PEERPID, &pid, &size) == 0,
                  size == socklen_t(MemoryLayout<pid_t>.size), pid > 0 else { return .unverified }
            return .listener(pid)
        }) ?? .unverified
    }
}
